//! `zeughaus-ci serve`: the one process that holds pipelines. Hosts park at
//! it, their runners enlist through them, editors read from it and reach
//! hosts through it, and forges post to its webhook intake.
//!
//! One weida listener carries every service: `/route/park` for hosts;
//! `/enlist` and `/artifacts` for the runners a host relays; `/route/open`,
//! `/ci`, `/events`, `/snapshot`, `/kraxn/view`, `/kraxn/catalog`,
//! `/manual` and `/state` for editors. Trust is pinned keys in both
//! directions. The listener lets in the editors under
//! `<state-dir>/clients/` and the hosts `ci.toml` names, and each service
//! then admits only the kind of peer it is for.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kraxn_weida::{CATALOG_PATH, Server, VIEW_PATH};
use weida::{
    Binding, EndpointAddr, Fingerprint, Listener, Publisher, Runtime, RuntimeConfig, ServerTls,
};
use zeughaus_link::{
    ARTIFACTS_PATH, CI_PATH, ENLIST_PATH, EVENTS_PATH, MANUAL_PATH, RELEASES_PATH, RuntimeEvent,
    SNAPSHOT_PATH, STATE_PATH, TOPIC_CI, credentials,
};

use crate::archive::Archive;
use crate::artifacts::ArtifactService;
use crate::config::{CiConfig, Shared};
use crate::enlist::EnlistService;
use crate::route::Hosts;
use crate::runners::Runners;
use crate::scheduler::{self, Alert, CiChange, Started};
use crate::secrets::{self, Secrets};
use crate::serve::{self, CiServer};
use crate::sessions::Sessions;
use crate::{hook, manual, route, transport};

/// How often the loop looks for alerts and changes the scheduler produced.
const DRAIN_INTERVAL: Duration = Duration::from_millis(100);

/// How often the session dispatcher looks for approved plans to start.
const DISPATCH_INTERVAL: Duration = Duration::from_secs(2);

/// How often the Claude sign-in looks whether its token wants renewing.
const CLAUDE_INTERVAL: Duration = Duration::from_secs(60);

/// The flags of `zeughaus-ci serve`.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub(crate) struct Args {
    /// Where the weida listener binds, for hosts, runners and editors.
    #[arg(long, value_name = "HOST:PORT")]
    pub listen: SocketAddr,
    /// Where the forges' webhooks are taken, over HTTP.
    #[arg(long, value_name = "HOST:PORT")]
    pub hook: Option<SocketAddr>,
    /// Where the channel releases are served over HTTPS, under the CI's own
    /// key, which a client pins as it pins the weida listener.
    #[arg(long, value_name = "HOST:PORT")]
    pub https: Option<SocketAddr>,
}

pub fn run(args: Args, state_dir: &Path) -> ExitCode {
    match serve(args, state_dir) {
        Ok(never) => match never {},
        Err(e) => {
            eprintln!("[ci] {e}");
            ExitCode::FAILURE
        }
    }
}

/// Replaces this process with `exe`, same arguments, after an update
/// replaced the file. The listeners are close-on-exec, so the new image binds
/// the same ports. Returns only when that failed; the CI then carries on.
#[cfg(unix)]
fn restart(exe: &Path) {
    use std::os::unix::process::CommandExt;

    eprintln!("[ci] restarting");
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .exec();
    eprintln!("[ci] restart failed: {e}");
}

/// No process image to replace: the service is started again by hand.
#[cfg(not(unix))]
fn restart(_exe: &Path) {
    eprintln!("[ci] a new build is installed; start the service again to run it");
}

/// Everything a bound listener keeps alive: dropping any of them stops
/// accepting.
struct Bound {
    url: String,
    /// The CI's own fingerprint, which hosts know it by.
    fingerprint: String,
    listener: Listener,
    _binding: Binding,
    runtime: Runtime,
}

/// Binds `listen` under the identity stored in `state_dir` and returns the
/// pinned URL that reaches it.
///
/// `client.pem` is not bootstrapped here: the CI is not the editor's local
/// runner, and an editor's key is provisioned under `clients/` by hand.
async fn bind(listen: SocketAddr, state_dir: &Path, config: &CiConfig) -> Result<Bound, String> {
    let identity = credentials::runner_identity(state_dir)?;
    let fingerprint = identity
        .fingerprint()
        .map_err(|e| format!("cannot fingerprint the CI identity: {e}"))?;
    let mut trust = credentials::client_trust(state_dir)?;
    for (alias, host) in &config.hosts {
        let pin = host
            .fingerprint
            .parse::<Fingerprint>()
            .map_err(|e| format!("host {alias}: {e}"))?;
        trust = trust.and_pin(pin);
    }
    let runtime =
        Runtime::new(RuntimeConfig::default()).map_err(|e| format!("weida runtime: {e}"))?;
    let listener = runtime.listener();
    let binding = listener
        .bind_quic(listen, ServerTls::new(identity).require_client(trust))
        .await
        .map_err(|e| format!("cannot bind {listen}: {e}"))?;
    let own = fingerprint.to_string();
    let url = EndpointAddr {
        host: announced_host(listen),
        port: Some(binding.local_addr().port()),
        path: "/".to_owned(),
        peer: Some(fingerprint),
    }
    .to_string();
    Ok(Bound {
        url,
        fingerprint: own,
        listener,
        _binding: binding,
        runtime,
    })
}

/// The host an editor dials. An unspecified address names no reachable host,
/// so loopback is announced instead.
fn announced_host(bind: SocketAddr) -> String {
    match bind.ip() {
        ip if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST).to_string(),
        ip => ip.to_string(),
    }
}

fn serve(args: Args, state_dir: &Path) -> Result<std::convert::Infallible, String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    eprintln!("[ci] state dir {}", state_dir.display());
    // Resolved now: after an update replaced the file, only this path names
    // the new binary.
    let exe = std::env::current_exe();
    // A build on trial counts this start, and the one that failed to come up
    // too often is replaced by the previous build before anything is bound.
    // Counted before `ci.toml` is read: a build that refuses it must be
    // rolled back, not restarted forever.
    if let Ok(exe) = &exe {
        zeughaus_update::boot(state_dir, exe, zeughaus_update::Product::Ci);
    }
    let config = match CiConfig::load(state_dir)? {
        Some(config) => Shared::new(config),
        None => return Err("no ci.toml".to_owned()),
    };

    let secrets = Secrets::new(config.get().secrets.clone(), state_dir);
    match secrets::check(&secrets, &config.get()) {
        Ok(lines) => {
            for line in lines {
                eprintln!("[ci] secrets: {line}");
            }
        }
        Err(e) => eprintln!("[ci] secrets: {e}"),
    }
    let claude = config
        .get()
        .claude
        .clone()
        .map(|claude| crate::claude::Claude::new(claude, Arc::clone(&secrets)));
    if let Some(claude) = &claude {
        let claude = Arc::clone(claude);
        std::thread::Builder::new()
            .name("zeughaus-ci-claude".to_owned())
            .spawn(move || {
                loop {
                    claude.tick(crate::now_secs());
                    std::thread::sleep(CLAUDE_INTERVAL);
                }
            })
            .map_err(|e| format!("cannot start the claude thread: {e}"))?;
    }
    if let Some(addr) = args.hook {
        hook::start(
            addr,
            Arc::clone(&config),
            Arc::clone(&secrets),
            state_dir.to_path_buf(),
        )?;
    }

    // The io driver is what quinn drives its UDP socket on, and the time
    // driver is what the transcript and reply timeouts sleep on.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("zeughaus-ci-async")
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))?;
    // Bound before anything is announced: an editor must never be handed an
    // endpoint that is not serving yet.
    let bound = rt.block_on(bind(args.listen, state_dir, &config.get()))?;
    eprintln!("[ci] endpoint {}", bound.url);
    credentials::write_endpoint(state_dir, &bound.url)
        .map_err(|e| format!("cannot write the endpoint file: {e}"))?;
    if let Some(addr) = args.https {
        crate::https::start(
            &rt,
            addr,
            state_dir,
            Arc::clone(&config),
            credentials::runner_identity(state_dir)?,
        )?;
    }
    // Every pipeline is on disk, so an update is a plain restart. The CI
    // follows its own release shelf.
    match exe {
        Ok(exe) => zeughaus_update::start(
            state_dir,
            exe.clone(),
            zeughaus_update::Product::Ci,
            Box::new(crate::release_source::ShelfSource {
                state_dir: state_dir.to_path_buf(),
            }),
            Box::new(|| true),
            Box::new(move || restart(&exe)),
            Box::new({
                let state_dir = state_dir.to_path_buf();
                move |from: &Path| crate::install::refresh(&state_dir, from)
            }),
        ),
        Err(e) => eprintln!("[ci] not updating: this executable cannot be located: {e}"),
    }

    // `Publisher::publish` is synchronous, but every weida handle was created
    // on this runtime and quinn's driver has to be reachable from this thread.
    let _enter = rt.enter();
    let runners = Arc::new(Runners::new());
    match crate::docs::migrate(state_dir) {
        Ok(0) => {}
        Ok(n) => eprintln!("[ci] docs: migrated {n} documents to tickets"),
        Err(e) => eprintln!("[ci] docs: {e}"),
    }
    let (docs_tx, docs_rx) = std::sync::mpsc::channel::<String>();
    let docs_lock = Arc::new(std::sync::Mutex::new(()));
    let hosts = Hosts::new();
    let (orders, archive_orders) = tokio::sync::mpsc::unbounded_channel();
    let (publish_tx, mut publish_rx) = tokio::sync::mpsc::unbounded_channel();
    let Started {
        alerts,
        changes,
        tx,
    } = scheduler::start(
        state_dir,
        Arc::clone(&config),
        Arc::clone(&secrets),
        Arc::clone(&runners),
        Arc::clone(&docs_lock),
        docs_tx.clone(),
        orders.clone(),
        publish_tx,
    );
    // Where the artifact service reports the releases it stored.
    let published_tx = tx.clone();
    let archive = Arc::new(Archive::new(
        state_dir.to_path_buf(),
        Arc::clone(&config),
        // No listener: its streams come in through `Archive::accept`, which
        // admits editors only.
        Server::detached(&bound.runtime, |_, _, _| None),
        hosts.clone(),
        bound.fingerprint.clone(),
        tx.clone(),
        rt.handle().clone(),
    ));
    rt.spawn(Arc::clone(&archive).run(archive_orders));
    let seq = Arc::new(AtomicU64::new(0));
    let listener = &bound.listener;
    let (sessions_tx, sessions_rx) = std::sync::mpsc::channel::<()>();
    let (session_alerts_tx, session_alerts) = std::sync::mpsc::channel::<scheduler::Alert>();
    let sessions = Arc::new(Sessions::new(
        state_dir.to_path_buf(),
        Arc::clone(&config),
        Arc::clone(&runners),
        Arc::clone(&docs_lock),
        docs_tx.clone(),
        sessions_tx,
        session_alerts_tx,
        hosts.clone(),
        orders,
    ));
    sessions.follow_live();
    {
        let sessions = Arc::clone(&sessions);
        std::thread::Builder::new()
            .name("zeughaus-ci-sessions".to_owned())
            .spawn(move || {
                loop {
                    sessions.dispatch(crate::now_secs());
                    std::thread::sleep(DISPATCH_INTERVAL);
                }
            })
            .map_err(|e| format!("cannot start the session dispatcher: {e}"))?;
    }
    {
        let onboarder = crate::onboard::Onboarder::new(
            state_dir.to_path_buf(),
            Arc::clone(&config),
            Arc::clone(&secrets),
            Arc::clone(&docs_lock),
            docs_tx.clone(),
        );
        std::thread::Builder::new()
            .name("zeughaus-ci-onboard".to_owned())
            .spawn(move || {
                loop {
                    onboarder.run_once(crate::now_secs());
                    std::thread::sleep(DISPATCH_INTERVAL);
                }
            })
            .map_err(|e| format!("cannot start the onboarding worker: {e}"))?;
    }
    #[cfg(unix)]
    reload_on_hangup(&rt, Arc::clone(&config), state_dir, docs_tx.clone());

    route::serve(listener, Arc::clone(&config), hosts.clone())?;
    for path in [VIEW_PATH, CATALOG_PATH] {
        let replier = listener
            .replier(path)
            .map_err(|e| format!("no archive service on {path}: {e}"))?;
        rt.spawn(Arc::clone(&archive).accept(replier));
    }
    match listener.replier(ENLIST_PATH) {
        Ok(replier) => {
            let service = Arc::new(EnlistService::new(
                Arc::clone(&config),
                Arc::clone(&runners),
                tx,
                Arc::clone(&sessions),
            ));
            rt.spawn(service.accept(replier));
        }
        Err(e) => return Err(format!("no enlist service: {e}")),
    }
    match listener.replier(ARTIFACTS_PATH) {
        Ok(replier) => {
            let service = ArtifactService::new(
                state_dir.to_path_buf(),
                Arc::clone(&config),
                Arc::clone(&runners),
            )
            .map_err(|e| format!("no artifact service: {e}"))?;
            let service = Arc::new(service);
            service.sweep(Duration::ZERO);
            rt.spawn(Arc::clone(&service).accept(replier));
            {
                let service = Arc::clone(&service);
                rt.spawn(async move {
                    while let Some(order) = publish_rx.recv().await {
                        let service = Arc::clone(&service);
                        let published = published_tx.clone();
                        tokio::spawn(async move {
                            let run = order.run.clone();
                            let result = service.publish(order).await;
                            let _ = published.send(scheduler::Msg::Published { run, result });
                        });
                    }
                });
            }
            rt.spawn(async move {
                let mut hourly = tokio::time::interval(Duration::from_secs(3600));
                hourly.tick().await;
                loop {
                    hourly.tick().await;
                    let service = Arc::clone(&service);
                    let swept = tokio::task::spawn_blocking(move || {
                        service.sweep(Duration::from_secs(3600));
                    });
                    if let Err(e) = swept.await {
                        eprintln!("[ci] artifact store sweep failed: {e}");
                    }
                }
            });
        }
        Err(e) => return Err(format!("no artifact service: {e}")),
    }
    match listener.replier(CI_PATH) {
        Ok(replier) => {
            let server = CiServer::new(
                state_dir.to_path_buf(),
                Arc::clone(&config),
                Arc::clone(&secrets),
                Arc::clone(&runners),
                Arc::clone(&archive),
                hosts,
                docs_lock,
                docs_tx,
                Arc::clone(&sessions),
            )
            .with_claude(claude.clone());
            rt.spawn(serve::serve(replier, Arc::new(server)));
        }
        Err(e) => return Err(format!("no ci service: {e}")),
    }
    match listener.replier(SNAPSHOT_PATH) {
        Ok(replier) => {
            rt.spawn(transport::serve_snapshots(
                replier,
                Arc::clone(&config),
                Arc::clone(&seq),
            ));
        }
        Err(e) => eprintln!("[ci] no snapshot service: {e}"),
    }
    match listener.replier(MANUAL_PATH) {
        Ok(replier) => {
            rt.spawn(manual::serve(
                replier,
                state_dir.to_path_buf(),
                Arc::clone(&config),
            ));
        }
        Err(e) => eprintln!("[ci] no manual service: {e}"),
    }
    match listener.replier(STATE_PATH) {
        Ok(replier) => {
            rt.spawn(crate::state::serve(
                replier,
                state_dir.to_path_buf(),
                Arc::clone(&config),
            ));
        }
        Err(e) => eprintln!("[ci] no state service: {e}"),
    }
    match listener.replier(RELEASES_PATH) {
        Ok(replier) => {
            rt.spawn(crate::releases::serve(
                replier,
                state_dir.to_path_buf(),
                Arc::clone(&config),
            ));
        }
        Err(e) => eprintln!("[ci] no release service: {e}"),
    }
    let publisher = match listener.publisher(EVENTS_PATH) {
        Ok(publisher) => Some(publisher),
        Err(e) => {
            eprintln!("[ci] no event stream: {e}");
            None
        }
    };

    let mut events = Events {
        publisher,
        seq,
        logged: None,
    };
    loop {
        while let Ok(alert) = alerts.try_recv() {
            events.alert(alert);
        }
        while let Ok(alert) = session_alerts.try_recv() {
            events.alert(alert);
        }
        while let Ok(change) = changes.try_recv() {
            sessions.pipeline_changed(&change.repo, &change.channel, change.number);
            events.change(change);
        }
        while let Ok(repo) = docs_rx.try_recv() {
            sessions.docs_changed(&repo);
            events.docs(repo);
        }
        while sessions_rx.try_recv().is_ok() {
            events.sessions();
        }
        std::thread::sleep(DRAIN_INTERVAL);
    }
}

/// Re-reads `[repos]` of ci.toml and `ci/onboarded/` on every SIGHUP
/// (`systemctl reload`), and tells editors which repositories changed.
#[cfg(unix)]
fn reload_on_hangup(
    rt: &tokio::runtime::Runtime,
    shared: Arc<Shared>,
    state_dir: &Path,
    docs_tx: std::sync::mpsc::Sender<String>,
) {
    use tokio::signal::unix::{SignalKind, signal};
    let _enter = rt.enter();
    let mut hangups = match signal(SignalKind::hangup()) {
        Ok(hangups) => hangups,
        Err(e) => {
            eprintln!("[ci] no SIGHUP handler: {e}");
            return;
        }
    };
    let state_dir = state_dir.to_path_buf();
    rt.spawn(async move {
        while hangups.recv().await.is_some() {
            let reloaded = tokio::task::spawn_blocking({
                let shared = Arc::clone(&shared);
                let state_dir = state_dir.clone();
                move || shared.reload(&state_dir)
            })
            .await
            .unwrap_or_else(|e| Err(format!("the reload failed: {e}")));
            match reloaded {
                Ok(changed) if changed.is_empty() => {
                    eprintln!("[ci] ci.toml reloaded: no repository changed");
                }
                Ok(changed) => {
                    eprintln!(
                        "[ci] ci.toml reloaded: repos changed: {}",
                        changed.join(", ")
                    );
                    for repo in changed {
                        let _ = docs_tx.send(repo);
                    }
                }
                Err(e) => eprintln!("[ci] ci.toml not reloaded: {e}"),
            }
        }
    });
}

/// Publishes what the scheduler reports on `/events`, numbered by one
/// process-wide sequence that `/snapshot` reports too.
struct Events {
    publisher: Option<Publisher>,
    seq: Arc<AtomicU64>,
    /// The last publish failure, logged once: a broken publisher fails on
    /// every event.
    logged: Option<String>,
}

impl Events {
    fn alert(&mut self, alert: Alert) {
        let seq = self.next_seq();
        self.emit(RuntimeEvent::Alert {
            seq,
            title: alert.title,
            body: alert.body,
        });
    }

    fn change(&mut self, change: CiChange) {
        let seq = self.next_seq();
        self.emit(RuntimeEvent::CiPipeline {
            seq,
            repo: change.repo,
            channel: change.channel,
            number: change.number,
        });
    }

    fn docs(&mut self, repo: String) {
        let seq = self.next_seq();
        self.emit(RuntimeEvent::CiDocs { seq, repo });
    }

    fn sessions(&mut self) {
        let seq = self.next_seq();
        self.emit(RuntimeEvent::CiSessions { seq });
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn emit(&mut self, event: RuntimeEvent) {
        let Some(publisher) = &self.publisher else {
            return;
        };
        if let Err(e) = publisher.publish(TOPIC_CI, event.encode()) {
            let text = e.to_string();
            if self.logged.as_deref() != Some(text.as_str()) {
                eprintln!("[ci] cannot publish on {TOPIC_CI}: {text}");
                self.logged = Some(text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unspecified_bind_is_announced_as_loopback() {
        let any: SocketAddr = "0.0.0.0:7444".parse().expect("addr");
        let wg: SocketAddr = "10.8.0.1:7444".parse().expect("addr");
        assert_eq!(announced_host(any), "127.0.0.1");
        assert_eq!(announced_host(wg), "10.8.0.1");
    }
}

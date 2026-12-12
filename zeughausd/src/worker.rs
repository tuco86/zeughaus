//! `zeughausd worker`: one per user of a host, started by the host's
//! daemon. It holds the user's graphs and executes them, serves what an
//! editor reads of them, runs jobs, maintenance, the CI's assignments and
//! agent sessions in terminals the daemon starts, and is reached only
//! through exchanges it parks at the daemon.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use weida::{PeerEvent, Runtime, RuntimeConfig, Trust};
use zeughaus_core::{NodeId, Value, ZeughausError};
use zeughaus_link::daemon::{DAEMON_GRAPHS_PATH, GraphSync};
use zeughaus_link::worker::WORKER_RESTART_PATH;
use zeughaus_link::{
    EVENTS_PATH, FEED_PATH, GRAPH_PATH, GraphChange, HOLD_PATH, RUNS_PATH, SNAPSHOT_PATH, Snapshot,
    TRIGGERS_PATH, TriggerRequest,
};
use zeughaus_route::client::LocalInfo;
use zeughaus_runtime::DeferredWork;

use crate::events::EventHub;
use crate::feed::{FeedServer, FrameRegistry};
use crate::graphs::GraphService;
use crate::jobs::{DaemonTerminals, JobHost, Terminals};
use crate::local::Daemon;
use crate::parked::{Route, handler};
use crate::runner::{AsyncResult, Runner};
use crate::{agents, enlist, jobs, maintain, runs, transport};

/// How long the loop blocks on the change channel before looking around.
///
/// The channel cannot be selected over together with the async-result
/// channel, so completed node work is picked up between batches. This is
/// therefore the worst-case latency for an async result -- short enough to be
/// imperceptible, long enough that an idle worker is free.
const TICK: Duration = Duration::from_millis(50);

/// How many unserved trigger presses are held. A press is a moment, so a deep
/// queue of them is worth nothing: what a button needs is that the next press
/// is taken, not that the hundredth one from a loop still is.
const TRIGGER_BACKLOG: usize = 32;

/// How many presses one iteration serves. The loop that takes them also
/// applies graph changes and serves the clocks, so a flood must not be able to
/// hold it in the press queue; the rest wait for the next iteration, which is
/// at most `TICK` away.
const MAX_PRESSES_PER_TURN: usize = 8;

/// The longest wait before parking at the daemon is tried again.
const PARK_RETRY_MAX: Duration = Duration::from_secs(10);

/// The flags of `zeughausd worker`.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    /// The daemon's local socket; `None` reads it from `local.json`.
    pub connect: Option<String>,
    pub keep_runs: usize,
}

/// Parses the worker's flags (without `--state-dir`, which every mode
/// shares).
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        connect: None,
        keep_runs: jobs::DEFAULT_KEEP_RUNS,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--connect" => parsed.connect = Some(value()?.clone()),
            "--keep-runs" => {
                let text = value()?;
                parsed.keep_runs = text
                    .parse()
                    .map_err(|e| format!("--keep-runs {text:?} is not a number: {e}"))?;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(parsed)
}

/// The daemon's socket on this machine: the system daemon's, else the one of
/// this user's own daemon.
fn local_socket(state_dir: &Path) -> Result<String, String> {
    zeughaus_route::client::local_json_candidates(state_dir)
        .iter()
        .find_map(|path| {
            let text = std::fs::read(path).ok()?;
            serde_json::from_slice::<LocalInfo>(&text).ok()
        })
        .map(|info| info.socket)
        .ok_or_else(|| "no zeughausd runs on this machine (no local.json); pass --connect".into())
}

/// Serves as the worker of `state_dir`'s user until stopped.
pub fn main(args: Args, state_dir: &Path) -> ExitCode {
    match serve(args, state_dir) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("[worker] {e}");
            ExitCode::FAILURE
        }
    }
}

fn serve(args: Args, state_dir: &Path) -> Result<ExitCode, String> {
    // Resolved once, now: after a rebuild replaced the file, the running
    // image is "(deleted)" and only this path still names the new binary,
    // which is what a restart executes.
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate this binary: {e}"))?;
    let connect = match args.connect {
        Some(connect) => connect,
        None => local_socket(state_dir)?,
    };

    // A unique id range per process, so a worker that creates ids (none
    // today, but nodes may spawn nodes) can never collide with a live
    // editor's.
    zeughaus_core::NodeId::seed_unique();
    zeughaus_core::EdgeId::seed_unique();

    // Windows ends no child with its parent: what this worker starts itself
    // (git, container engines, VMs) is in a job that ends with the process.
    // The job holds this process too, so its handle stays open until the
    // process ends: a drop on an early return would end the worker before
    // it says why, and with exit code 0.
    #[cfg(windows)]
    if let Err(e) = crate::winjob::Job::kill_on_close()
        .and_then(|job| job.assign_self().map(|()| std::mem::forget(job)))
    {
        eprintln!("[worker] children will outlive this process: {e}");
    }
    // Held for the life of the process; on unix released by `exec` (the
    // file is close-on-exec) and taken again by the image that replaces it.
    let _state_lock = lock_state_dir(state_dir)?;
    // A malformed `enlist.toml` is refused before anything is served: a
    // worker that silently stays out of the CI would leave its jobs waiting.
    let enlist_config = enlist::config::load(state_dir)?;
    eprintln!("[worker] state dir {}", state_dir.display());

    // Node work that has to run off the event loop, and the feed server. Four
    // workers because the feed's tasks live here: they box-filter frames,
    // which is milliseconds of CPU that must not sit in front of the
    // transport's driver on a single worker. Blocking node work (LLM
    // requests, screen capture) goes to the blocking pool from here, which is
    // what turns a panicking node into a reported error instead of a node
    // left pending forever.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("zeughaus-worker")
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))?;
    let _enter = rt.enter();
    let runtime =
        Runtime::new(RuntimeConfig::default()).map_err(|e| format!("cannot start weida: {e}"))?;
    let daemon = Arc::new(rt.block_on(Daemon::connect(&runtime, &connect))?);
    daemon.watch();
    eprintln!("[worker] connected to the daemon at {connect}");

    let terminals: Arc<dyn Terminals> = Arc::new(DaemonTerminals {
        daemon: Arc::clone(&daemon),
        handle: rt.handle().clone(),
    });
    let runs = Arc::new(runs::RunDirs::new(state_dir, args.keep_runs));
    let host = Arc::new(JobHost::new(Arc::clone(&terminals), runs));
    host.adopt_runs();
    if let Some(config) = enlist_config {
        let agents: Arc<dyn enlist::SessionHost> = Arc::new(agents::Agents::new(
            Arc::clone(&terminals),
            state_dir.to_owned(),
            exe.clone(),
        ));
        enlist::start(
            Arc::clone(&host),
            Arc::clone(&daemon),
            Some(agents),
            config,
            state_dir,
            exe.clone(),
        )?;
    }
    // What a failed maintenance task asks the loop below to publish.
    let (alert_tx, alert_rx) = std::sync::mpsc::channel::<maintain::Alert>();
    // Maintenance runs as the worker's runs, and this binary's path is its
    // `timeout` wrapper.
    maintain::start(
        Arc::clone(&host),
        state_dir.to_owned(),
        exe.clone(),
        alert_tx,
    );

    let frames = Arc::new(FrameRegistry::new());
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let events = EventHub::default();
    // Bounded: a press is a moment, and a peer that presses in a loop must not
    // be able to make this process grow.
    let (trigger_tx, trigger_rx) = std::sync::mpsc::sync_channel::<TriggerRequest>(TRIGGER_BACKLOG);
    let (graphs, graph_rx, initial) = GraphService::load(state_dir);
    let restart_asked = Arc::new(AtomicBool::new(false));
    let routes = routes(
        state_dir,
        &graphs,
        &frames,
        &snapshot,
        &events,
        &host,
        trigger_tx,
        &restart_asked,
    );
    let parking = runtime.requester(Trust::by_address());
    let park_url = daemon.park_url();
    let _parked = rt.block_on(async {
        let mut delay = Duration::from_millis(250);
        while let Err(e) = parking.connect(&park_url).await {
            eprintln!("[worker] cannot park at the daemon: {e}");
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(PARK_RETRY_MAX);
        }
        crate::parked::serve(
            parking,
            park_url,
            zeughaus_update::manifest::own_build(),
            routes,
        )
    });

    let mut runner = Runner::new(
        Arc::clone(&frames),
        events,
        Arc::clone(&snapshot),
        Some(Arc::clone(&host)),
    );
    let (async_tx, async_rx) = std::sync::mpsc::channel::<(NodeId, AsyncResult)>();

    // The document as loaded: every node before any edge, in document order,
    // so an edge always finds both of its nodes.
    for node in initial.nodes {
        runner.apply(GraphChange::NodeUpsert { node });
    }
    for edge in initial.edges {
        runner.apply(GraphChange::EdgeInsert { edge });
    }
    // The workspace takes its first look even when the document is empty,
    // so a pane of a graph that was deleted meanwhile goes too.
    runner.graphs_changed();
    let graph_sync = watch::Sender::new(runner.graph_sync());
    rt.spawn(sync_graphs(Arc::clone(&daemon), graph_sync.subscribe()));
    let deferred = runner.pass();
    dispatch(&rt, &async_tx, deferred);

    // Stopping drains. A signal holds the host so no further run starts and
    // the loop leaves once the live ones have finished.
    let stopping = Arc::new(AtomicBool::new(false));
    {
        let stopping = Arc::clone(&stopping);
        let host = Arc::clone(&host);
        rt.spawn(async move {
            wait_for_stop().await;
            host.hold(true);
            stopping.store(true, Ordering::SeqCst);
        });
    }
    #[cfg(unix)]
    {
        let restart_asked = Arc::clone(&restart_asked);
        rt.spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let Ok(mut usr1) = signal(SignalKind::user_defined1()) else {
                return;
            };
            while usr1.recv().await.is_some() {
                restart_asked.store(true, Ordering::SeqCst);
            }
        });
    }
    // Whether the draining line has been written: the loop turns twenty times
    // a second and the reason for waiting is worth saying once.
    let mut draining = false;
    loop {
        if restart_asked.swap(false, Ordering::SeqCst) {
            graphs.persist(true);
            restart(&exe);
        }
        if stopping.load(Ordering::SeqCst) {
            let live = host.live_runs();
            if live == 0 {
                graphs.persist(true);
                eprintln!("[worker] stopped");
                return Ok(ExitCode::SUCCESS);
            }
            if !draining {
                draining = true;
                eprintln!("[worker] draining {live} runs; new jobs refused");
            }
        }

        // Block for the first change, then take whatever else is already
        // queued: one pass per burst of edits rather than one per edit. The
        // wait is capped by whatever a clocked node is waiting for, so a 30 Hz
        // timer is served on time instead of at the polling interval.
        let mut changes = Vec::new();
        match graph_rx.recv_timeout(runner.next_wait(TICK)) {
            Ok(change) => changes.push(change),
            Err(RecvTimeoutError::Timeout) => {}
            // The sender is held by the graph service, which this process owns
            // for its whole life.
            Err(RecvTimeoutError::Disconnected) => {
                return Err("the graph channel closed".to_owned());
            }
        }
        while let Ok(change) = graph_rx.try_recv() {
            changes.push(change);
        }

        let mut results = Vec::new();
        while let Ok(result) = async_rx.try_recv() {
            results.push(result);
        }

        // A press is a request from an editor, so it is drained like any other
        // input to the pass, at most `MAX_PRESSES_PER_TURN` per turn.
        let mut fired = false;
        let presses: Vec<TriggerRequest> = std::iter::from_fn(|| trigger_rx.try_recv().ok())
            .take(MAX_PRESSES_PER_TURN)
            .collect();

        // The changes before any result or press: a result delivered against a
        // stale graph would still run the downstream nodes of a node this
        // batch deleted.
        let had_changes = !changes.is_empty();
        for change in changes {
            runner.apply(change);
        }

        // Clocked nodes are what make a source a source: nothing upstream ever
        // wakes a screen capture, so without this the graph produces one frame
        // and stops.
        let ticked = runner.mark_due_ticks();

        for (node_id, result) in results {
            let deferred = runner.deliver(node_id, result);
            dispatch(&rt, &async_tx, deferred);
        }

        for press in presses {
            fired |= runner.trigger(press.node_id, press.payload, press.external);
        }

        while let Ok(alert) = alert_rx.try_recv() {
            runner.report_alert(alert.title, alert.body);
        }

        if had_changes || ticked || fired {
            let deferred = runner.pass();
            dispatch(&rt, &async_tx, deferred);
            if runner.graphs_changed() {
                graph_sync.send_replace(runner.graph_sync());
            }
        }

        graphs.persist(false);
    }
}

/// The worker's paths, each served from a parked exchange.
#[allow(clippy::too_many_arguments)]
fn routes(
    state_dir: &Path,
    graphs: &GraphService,
    frames: &Arc<FrameRegistry>,
    snapshot: &Arc<Mutex<Snapshot>>,
    events: &EventHub,
    host: &Arc<JobHost>,
    triggers: std::sync::mpsc::SyncSender<TriggerRequest>,
    restart_asked: &Arc<AtomicBool>,
) -> BTreeMap<&'static str, Route> {
    let mut routes = BTreeMap::new();
    let mut add = |path: &'static str, control: bool, handler| {
        routes.insert(path, Route { handler, control });
    };
    let graphs = graphs.clone();
    add(
        GRAPH_PATH,
        false,
        handler(move |exchange| graphs.clone().serve(exchange)),
    );
    let feeds = FeedServer::new(Arc::clone(frames));
    add(
        FEED_PATH,
        false,
        handler(move |exchange| Arc::clone(&feeds).serve(exchange)),
    );
    let snapshot = Arc::clone(snapshot);
    add(
        SNAPSHOT_PATH,
        false,
        handler(move |exchange| transport::serve_snapshot(exchange, Arc::clone(&snapshot))),
    );
    add(
        TRIGGERS_PATH,
        true,
        handler(move |exchange| transport::serve_trigger(exchange, triggers.clone())),
    );
    let events = events.clone();
    add(
        EVENTS_PATH,
        false,
        handler(move |exchange| events.clone().serve(exchange)),
    );
    let hold_host = Arc::clone(host);
    add(
        HOLD_PATH,
        true,
        handler(move |exchange| jobs::serve_hold(exchange, Arc::clone(&hold_host))),
    );
    let dir = state_dir.to_owned();
    add(
        RUNS_PATH,
        false,
        handler(move |exchange| runs::serve_runs(exchange, dir.clone())),
    );
    #[cfg(unix)]
    {
        let dir = state_dir.to_owned();
        let cache = Arc::new(crate::projects::ProjectsCache::default());
        add(
            zeughaus_link::PROJECTS_PATH,
            false,
            handler(move |exchange| {
                crate::projects::serve(exchange, dir.clone(), Arc::clone(&cache))
            }),
        );
    }
    let restart_asked = Arc::clone(restart_asked);
    add(
        WORKER_RESTART_PATH,
        true,
        handler(move |exchange| {
            let restart_asked = Arc::clone(&restart_asked);
            async move {
                eprintln!("[worker] the daemon runs another build; restarting into it");
                restart_asked.store(true, Ordering::SeqCst);
                let _ = exchange.reply(&[]).await;
            }
        }),
    );
    routes
}

/// Tells the daemon which graphs the document holds, for the tabs that show
/// them: the newest state whenever it changes, and again whenever the
/// daemon's connection comes back, since a restarted daemon knows none.
async fn sync_graphs(daemon: Arc<Daemon>, mut sync: watch::Receiver<GraphSync>) {
    let mut events = daemon.events();
    loop {
        let latest = sync.borrow_and_update().clone();
        let told: Result<(), String> = daemon.call(DAEMON_GRAPHS_PATH, &latest).await;
        if let Err(e) = told {
            eprintln!("[worker] cannot tell the daemon the graphs: {e}");
        }
        tokio::select! {
            changed = sync.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            event = events.recv() => match event {
                Some(PeerEvent::Connected { .. }) => {}
                Some(_) => continue,
                None => return,
            },
        }
    }
}

/// Hands deferred node work to the blocking pool, reporting each outcome back
/// over `tx`.
///
/// The join handle is awaited on a runtime worker rather than here, because the
/// work takes seconds (an LLM request) and the event loop has to keep serving
/// edits meanwhile. A join failure is reported like any other error: the
/// executor holds every downstream node back while a node is pending, so a
/// panicking node that never reported would freeze that whole subtree.
fn dispatch(
    rt: &tokio::runtime::Runtime,
    tx: &Sender<(NodeId, AsyncResult)>,
    deferred: DeferredWork,
) {
    for (node_id, work) in deferred {
        let tx = tx.clone();
        rt.spawn(async move {
            let outputs: Result<HashMap<String, Value>, ZeughausError> =
                tokio::task::spawn_blocking(move || work.run())
                    .await
                    .unwrap_or_else(|e| {
                        Err(ZeughausError::ExecutionFailed(format!(
                            "background task failed: {e}"
                        )))
                    });
            let _ = tx.send((node_id, outputs.map_err(|e| e.to_string())));
        });
    }
}

/// Resolves when this process is asked to stop.
///
/// Both signals mean the same thing here -- a terminal's Ctrl-C and a service
/// manager's `SIGTERM` -- and both are answered by draining rather than by
/// dying, which is why they are awaited instead of left to the default
/// disposition.
async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            // No SIGTERM handler is not a reason to ignore Ctrl-C too.
            Err(e) => {
                eprintln!("[worker] no SIGTERM handler: {e}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Replaces this process with `exe`, same PID and arguments: its terminals
/// live in their shims and the graphs were just saved. Returns only when
/// that failed; the worker then carries on as it was.
#[cfg(unix)]
fn restart(exe: &Path) {
    use std::os::unix::process::CommandExt;
    eprintln!("[worker] restarting");
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .exec();
    eprintln!("[worker] restart failed: {e}");
}

/// Windows: the worker ends, and its daemon starts the new binary.
#[cfg(windows)]
fn restart(_exe: &Path) {
    eprintln!("[worker] restarting");
    std::process::exit(0)
}

/// Takes `<state-dir>/runner.lock`, or says which process holds it: two
/// workers on one state directory would run the same graphs and adopt the
/// same runs. A Windows service that restarts starts a worker while the one
/// before still runs and parks again.
fn lock_state_dir(state_dir: &Path) -> Result<std::fs::File, String> {
    use std::io::{Read, Seek, Write};

    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    let path = state_dir.join("runner.lock");
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            let mut holder = String::new();
            // Windows refuses to read what another process holds locked.
            let _ = file.read_to_string(&mut holder);
            let holder = match holder.trim() {
                "" => String::new(),
                pid => format!(" (pid {pid})"),
            };
            return Err(format!(
                "another worker{holder} serves {}",
                state_dir.display()
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(format!("cannot lock {}: {e}", path.display()));
        }
    }
    let _ = file.set_len(0);
    let _ = file.rewind();
    let _ = writeln!(file, "{}", std::process::id());
    Ok(file)
}

/// The state directory `--state-dir <path>` names, if any.
pub fn explicit_state_dir(args: &[String]) -> Result<Option<PathBuf>, String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--state-dir" {
            let text = rest.next().ok_or("--state-dir needs a path argument")?;
            return Ok(Some(PathBuf::from(text)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_flags_the_daemon_starts_a_worker_with_parse() {
        assert_eq!(
            parse(&args(&[
                "--connect",
                "weida+unix://%2Fs/",
                "--keep-runs",
                "20"
            ])),
            Ok(Args {
                connect: Some("weida+unix://%2Fs/".to_owned()),
                keep_runs: 20
            })
        );
        assert_eq!(parse(&args(&[])).map(|a| a.connect), Ok(None));
        assert!(parse(&args(&["--feed-addr", "10.0.0.1:7443"])).is_err());
        assert!(parse(&args(&["--keep-runs"])).is_err());
        assert!(parse(&args(&["--keep-runs", "x"])).is_err());
    }
}

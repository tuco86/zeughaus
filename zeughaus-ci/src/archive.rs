//! The archive: the CI keeps the logs of what it starts, its jobs' runs and
//! its agent sessions.
//!
//! Their terminals live in shims on their hosts. The CI follows each one
//! through its router (`kraxn_weida::follow` over a [`PoolDial`] into the
//! host's parked exchanges) into a replica in a directory: `log/` of the
//! job's transcript directory, `ci/sessions/<id>/log` of a session. The
//! replica is published on the CI's own kraxn server as the run's id, or
//! `session-<id>`, which editors view on `/kraxn/view` and list on
//! `/kraxn/catalog`. The CI's acknowledgements let the shim release its
//! history, and the shim exits once the CI holds the end of its log.
//!
//! Following stops [`ACK_GRACE`] after the replica holds the end of the log,
//! when its acknowledgement is out, or [`AFTER_END`] after the job or session
//! ended without it; a log that ended stays published as a stored one. A
//! stored log is published again when an editor asks for it
//! ([`Archive::publish`]). At most [`MAX_PUBLISHED`] stored logs are, and the
//! one asked for longest ago is withdrawn first. One replica writes a
//! directory at a time: a log that is followed is never opened as a stored
//! one.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kraxn::{Dimensions, Replica, SizePolicy};
use kraxn_fs::DirStore;
use kraxn_weida::{Finishing, REPLICATE_PATH, Server};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use weida::{Replier, TransferMeta};
use zeughaus_link::ci::LiveRoute;
use zeughaus_link::enlist::parse_run_id;
use zeughaus_link::route::{Access, Address, Caller, Forward, Service};
use zeughaus_route::PoolDial;

use crate::config::{Shared, valid_name};
use crate::route::Hosts;
use crate::scheduler::{Msg, transcript_dir};
use crate::transport::editor_principal;

/// How long following goes on after its job or session ended while the log
/// has not: the host may be away for a while.
const AFTER_END: Duration = Duration::from_secs(600);

/// How long following goes on once the replica holds the end of the log:
/// long enough for its acknowledgement, which lets the shim exit, to go out.
const ACK_GRACE: Duration = Duration::from_secs(5);

/// How often a follower looks whether its log ended.
const CHECK: Duration = Duration::from_secs(1);

/// Stored logs published at once.
pub const MAX_PUBLISHED: usize = 16;

/// The screen of a job's terminal, whatever its viewers' sizes.
const JOB_SCREEN: Dimensions = Dimensions {
    cols: 500,
    rows: 24,
};

/// What the scheduler and the session registry ask of the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// Follow the terminal of job run `run`.
    FollowJob { run: String, live: LiveRoute },
    /// Follow the terminal of agent session `id`.
    FollowSession { id: u64, live: LiveRoute },
    /// Job run `run` ended: following stops once its log ended, or
    /// [`AFTER_END`] from now.
    JobEnded { run: String },
    /// Agent session `id` ended, as [`Order::JobEnded`].
    SessionEnded { id: u64 },
}

/// Where orders reach the archive.
pub type Orders = mpsc::UnboundedSender<Order>;

/// The name of an agent session's log on the CI's server.
pub fn session_name(id: u64) -> String {
    format!("session-{id}")
}

/// Where an agent session's log is kept.
pub fn session_dir(state_dir: &Path, id: u64) -> PathBuf {
    crate::ci_dir(state_dir)
        .join("sessions")
        .join(id.to_string())
        .join("log")
}

/// One followed or stored log.
#[derive(Debug, Clone)]
struct Log {
    /// Its session on the CI's server.
    name: String,
    dir: PathBuf,
    policy: SizePolicy,
    /// The run of a job, whose end the scheduler waits for.
    run: Option<String>,
}

impl Log {
    /// The log of job run `run`; `None` when `run` names no job.
    fn job(state_dir: &Path, run: &str) -> Option<Log> {
        let (repo, number, job) = parse_run_id(run)?;
        (valid_name(&repo) && valid_name(&job)).then(|| Log {
            name: run.to_owned(),
            dir: transcript_dir(state_dir, &repo, number, &job).join("log"),
            policy: SizePolicy::Manual(JOB_SCREEN),
            run: Some(run.to_owned()),
        })
    }

    fn session(state_dir: &Path, id: u64) -> Log {
        Log {
            name: session_name(id),
            dir: session_dir(state_dir, id),
            policy: SizePolicy::Latest,
            run: None,
        }
    }
}

/// A log followed from its host.
struct Followed {
    /// Tells a follower which entry is its own.
    id: u64,
    live: LiveRoute,
    /// When following stops at the latest: set once the job or session
    /// ended. Dropping it stops the follower.
    until: watch::Sender<Option<Instant>>,
}

/// A stored log published for editors; dropping it withdraws the log.
struct Published {
    name: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Published {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Logs {
    followed: HashMap<String, Followed>,
    /// The one asked for longest ago first.
    stored: VecDeque<Published>,
    next: u64,
}

pub struct Archive {
    state_dir: PathBuf,
    config: Arc<Shared>,
    server: Server,
    hosts: Hosts,
    /// The CI's own fingerprint, which hosts know it by.
    ci: String,
    /// Where the end of a followed job's log is reported.
    scheduler: Sender<Msg>,
    runtime: tokio::runtime::Handle,
    logs: Mutex<Logs>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Archive {
    /// An archive whose logs are published on `server`, a server on no
    /// listener: its streams come through [`Archive::accept`].
    pub fn new(
        state_dir: PathBuf,
        config: Arc<Shared>,
        server: Server,
        hosts: Hosts,
        ci: String,
        scheduler: Sender<Msg>,
        runtime: tokio::runtime::Handle,
    ) -> Archive {
        Archive {
            state_dir,
            config,
            server,
            hosts,
            ci,
            scheduler,
            runtime,
            logs: Mutex::default(),
        }
    }

    /// An archive on a runtime of the tests' own, for tests that publish
    /// stored logs and follow nothing.
    #[cfg(test)]
    pub fn standalone(state_dir: PathBuf, config: Arc<Shared>, hosts: Hosts) -> Arc<Archive> {
        static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> =
            std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .expect("a tokio runtime")
            });
        let handle = RUNTIME.handle().clone();
        let runtime = weida::Runtime::with_handle(handle.clone(), weida::RuntimeConfig::default());
        Arc::new(Archive::new(
            state_dir,
            config,
            Server::detached(&runtime, |_, _, _| None),
            hosts,
            String::new(),
            std::sync::mpsc::channel().0,
            handle,
        ))
    }

    /// Carries out `orders` until every sender is gone.
    pub async fn run(self: Arc<Self>, mut orders: mpsc::UnboundedReceiver<Order>) {
        while let Some(order) = orders.recv().await {
            match order {
                Order::FollowJob { run, live } => match Log::job(&self.state_dir, &run) {
                    Some(log) => self.follow(log, live),
                    None => eprintln!("[archive] {run} is no run id"),
                },
                Order::FollowSession { id, live } => {
                    self.follow(Log::session(&self.state_dir, id), live);
                }
                Order::JobEnded { run } => self.ended(&run),
                Order::SessionEnded { id } => self.ended(&session_name(id)),
            }
        }
    }

    /// Serves the streams `replier` accepts, of `/kraxn/view` or
    /// `/kraxn/catalog`, to editors with view access, until the replier
    /// goes away. Every other peer is refused.
    pub async fn accept(self: Arc<Self>, replier: Replier) {
        loop {
            let mut request = match replier.accept().await {
                Ok(request) => request,
                Err(e) => {
                    eprintln!("[archive] stopped serving viewers: {e}");
                    return;
                }
            };
            let archive = Arc::clone(&self);
            tokio::spawn(async move {
                if let Err(why) = editor_principal(&archive.config.get(), request.meta()) {
                    eprintln!("[archive] refused a viewer that {why}");
                    request.refuse(weida::ErrorCode::Rejected).await;
                    return;
                }
                let peer = request.meta().peer.clone();
                let from = request.take_body();
                let Ok(to) = request.reply(TransferMeta::default()).await else {
                    return;
                };
                archive
                    .server
                    .serve_stream(from, Finishing(Some(to)), peer, kraxn_weida::Access::View)
                    .await;
            });
        }
    }

    /// Publishes the stored log `name` from `dir` for editors, unless it is
    /// followed or published already; it is the one asked for last then.
    /// `Err` when `dir` holds no log. Blocks on the store.
    pub fn publish(&self, name: &str, dir: &Path) -> Result<(), String> {
        let mut logs = lock(&self.logs);
        if logs.followed.contains_key(name) {
            return Ok(());
        }
        if let Some(at) = logs.stored.iter().position(|p| p.name == name) {
            let asked = logs.stored.remove(at).expect("found above");
            logs.stored.push_back(asked);
            return Ok(());
        }
        // Under the lock: a follower that starts meanwhile must not write
        // the directory while this replica opens it and cuts torn tails.
        let replica =
            Replica::open(DirStore::new(dir)).map_err(|e| format!("cannot open the log: {e}"))?;
        if replica.log().is_none() {
            return Err("no log is stored".to_owned());
        }
        self.keep(&mut logs, name, Arc::new(Mutex::new(replica)));
        Ok(())
    }

    /// Withdraws the stored log `name`; a followed one goes on.
    pub fn unpublish(&self, name: &str) {
        lock(&self.logs).stored.retain(|p| p.name != name);
    }

    /// Publishes `replica` as the stored log `name`, withdrawing the one
    /// asked for longest ago past [`MAX_PUBLISHED`].
    fn keep(&self, logs: &mut Logs, name: &str, replica: Arc<Mutex<Replica<DirStore>>>) {
        let mut session = self.server.publish(name, replica, SizePolicy::Latest);
        // Nothing upstream takes a stored log's events: they are taken so
        // that they do not pile up.
        let task = self
            .runtime
            .spawn(async move { while session.event().await.is_some() {} });
        logs.stored.retain(|p| p.name != name);
        if logs.stored.len() >= MAX_PUBLISHED {
            logs.stored.pop_front();
        }
        logs.stored.push_back(Published {
            name: name.to_owned(),
            task,
        });
    }

    /// Starts following `log` at `live`, unless it is followed already.
    fn follow(self: &Arc<Self>, log: Log, live: LiveRoute) {
        let mut logs = lock(&self.logs);
        if let Some(followed) = logs.followed.get(&log.name) {
            if followed.live != live {
                eprintln!(
                    "[archive] {}: followed at terminal {} already, not {}",
                    log.name, followed.live.terminal, live.terminal
                );
            }
            return;
        }
        // The follower's replica is the one that writes the directory now.
        logs.stored.retain(|p| p.name != log.name);
        let id = logs.next;
        logs.next += 1;
        let (until, stop) = watch::channel(None);
        // The follower removes its entry when it ends; it waits for this
        // lock, so the entry is in place by then.
        self.runtime
            .spawn(Arc::clone(self).supervise(id, log.clone(), live.clone(), stop));
        logs.followed.insert(log.name, Followed { id, live, until });
    }

    /// The job or session of `name` ended: following stops [`AFTER_END`]
    /// from now unless its log ends first.
    fn ended(&self, name: &str) {
        if let Some(followed) = lock(&self.logs).followed.get(name) {
            followed
                .until
                .send_replace(Some(Instant::now() + AFTER_END));
        }
    }

    /// Follows `log` until it ends, then removes its entry; a log that
    /// ended stays published as a stored one. The scheduler learns of a
    /// job's end as soon as the replica holds it, and in any case when
    /// following stops.
    async fn supervise(
        self: Arc<Self>,
        id: u64,
        log: Log,
        live: LiveRoute,
        mut stop: watch::Receiver<Option<Instant>>,
    ) {
        let mut reported = false;
        let ended = self.follow_log(&log, &live, &mut stop, &mut reported).await;
        let ended = match ended {
            Ok(ended) => ended,
            Err(e) => {
                eprintln!("[archive] {}: {e}", log.name);
                None
            }
        };
        {
            let mut logs = lock(&self.logs);
            if logs.followed.get(&log.name).is_some_and(|f| f.id == id) {
                logs.followed.remove(&log.name);
                if let Some(replica) = ended {
                    self.keep(&mut logs, &log.name, replica);
                }
            }
        }
        if !reported {
            self.report(&log);
        }
    }

    /// Tells the scheduler that following job `log` reached its end.
    fn report(&self, log: &Log) {
        if let Some(run) = &log.run {
            let _ = self.scheduler.send(Msg::Archived { run: run.clone() });
        }
    }

    /// Follows `log` from `live` into its directory until the replica holds
    /// its end and [`ACK_GRACE`] passed, or `stop` says to stop. The
    /// replica, when it holds the end.
    async fn follow_log(
        &self,
        log: &Log,
        live: &LiveRoute,
        stop: &mut watch::Receiver<Option<Instant>>,
        reported: &mut bool,
    ) -> Result<Option<Arc<Mutex<Replica<DirStore>>>>, String> {
        let dir = log.dir.clone();
        let replica = tokio::task::spawn_blocking(move || Replica::open(DirStore::new(dir)))
            .await
            .map_err(|e| format!("cannot open the log: {e}"))?
            .map_err(|e| format!("cannot open the log: {e}"))?;
        let replica = Arc::new(Mutex::new(replica));
        if lock(&replica).finished().is_some() {
            return Ok(Some(replica));
        }
        let alias = self
            .config
            .get()
            .host_of_fingerprint(&live.host)
            .map(str::to_owned)
            .ok_or_else(|| format!("host {} is no host of ci.toml", live.host))?;
        let upstream = PoolDial {
            pool: self.hosts.clone(),
            key: alias,
            forward: Forward {
                caller: Caller::Ci {
                    ci: self.ci.clone(),
                    on_behalf: None,
                },
                to: Address {
                    user: Some(live.user.clone()),
                    service: Service::Session(live.terminal),
                },
                access: Access::View,
                path: REPLICATE_PATH.to_owned(),
            },
        };
        let mut following = kraxn_weida::follow(
            &self.server,
            &log.name,
            Arc::clone(&replica),
            upstream,
            &live.terminal.to_string(),
            log.policy,
        );
        let mut check = tokio::time::interval(CHECK);
        let mut end_held: Option<Instant> = None;
        loop {
            tokio::select! {
                event = following.event() => {
                    // Replicas of the archive acknowledge to it: it releases
                    // nothing for them.
                    if event.is_none() {
                        let why = following.ended().await;
                        return Err(why.map_or_else(|| "following ended".to_owned(), |e| e.to_string()));
                    }
                }
                changed = stop.changed() => {
                    if changed.is_err() {
                        return Ok(None);
                    }
                }
                _ = check.tick() => {
                    let now = Instant::now();
                    if end_held.is_none() && lock(&replica).finished().is_some() {
                        end_held = Some(now);
                        self.report(log);
                        *reported = true;
                    }
                    if end_held.is_some_and(|at| now >= at + ACK_GRACE) {
                        return Ok(Some(replica));
                    }
                    if stop.borrow().is_some_and(|until| now >= until) {
                        return Err(format!(
                            "its log did not end within {} minutes of its end",
                            AFTER_END.as_secs() / 60
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_log_lies_in_its_transcript_directory_and_a_session_log_by_its_id() {
        let state = Path::new("/state");
        let job = Log::job(state, "view.3.build").unwrap();
        assert_eq!(job.name, "view.3.build");
        assert_eq!(
            job.dir,
            transcript_dir(state, "view", 3, "build").join("log")
        );
        assert_eq!(job.policy, SizePolicy::Manual(JOB_SCREEN));
        assert_eq!(job.run.as_deref(), Some("view.3.build"));
        // A run id is joined into a path only when its names are names.
        assert!(Log::job(state, "../x.3.build").is_none());
        assert!(Log::job(state, "view.x.build").is_none());
        let session = Log::session(state, 7);
        assert_eq!(session.name, "session-7");
        assert_eq!(session.dir, Path::new("/state/ci/sessions/7/log"));
        assert_eq!(session.run, None);
    }

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`).
    mod io {
        use std::pin::Pin;

        use kraxn::{LogId, MemStore, Options, Output, Reader, Recorder, Target};
        use kraxn_weida::{Dial, Down, Duplex, View};
        use weida::{PeerIdentity, Runtime, RuntimeConfig, Trust};
        use zeughaus_link::route::{Backend, Park, ROUTE_MAJOR, ROUTE_PARK_PATH};
        use zeughaus_route::{park, parks};

        use super::*;
        use crate::config::CiConfig;

        const HOST: &str =
            "sha256:0000000000000000000000000000000000000000000000000000000000000001";
        const EDITOR: &str =
            "sha256:0000000000000000000000000000000000000000000000000000000000000009";

        /// Joins the archive's server as an editor would through
        /// `Archive::accept`, over an in-memory stream.
        struct Editor(Arc<Archive>);

        impl Dial for Editor {
            fn open(
                &self,
            ) -> Pin<Box<dyn Future<Output = Result<Duplex, kraxn_weida::Error>> + Send + '_>>
            {
                Box::pin(async move {
                    let (client, server) = tokio::io::duplex(1 << 16);
                    let (server_from, server_to) = tokio::io::split(server);
                    let (client_from, client_to) = tokio::io::split(client);
                    let archive = Arc::clone(&self.0);
                    tokio::spawn(async move {
                        let peer = PeerIdentity::Key(EDITOR.parse().unwrap());
                        archive
                            .server
                            .serve_stream(
                                server_from,
                                server_to,
                                Some(peer),
                                kraxn_weida::Access::View,
                            )
                            .await;
                    });
                    Ok(Duplex::new(client_to, client_from))
                })
            }
        }

        /// A host parks at the CI's router, a shim's recorder behind it
        /// serves its replicas, and the archive follows the run's terminal
        /// into the job's transcript directory until the log ended; an
        /// editor then views the archived log.
        #[tokio::test(flavor = "multi_thread")]
        async fn archive_follows_a_parked_shim() {
            let state =
                std::env::temp_dir().join(format!("zci-archive-follow-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&state);
            let config = Shared::new(
                CiConfig::parse(&format!(
                    "default_runner = \"r\"\n[hosts.h]\nfingerprint = \"{HOST}\"\n\
                     [runners.r]\nhost = \"h\"\nuser = \"zeughaus\"\n"
                ))
                .unwrap(),
            );
            let runtime = Runtime::new(RuntimeConfig::default()).unwrap();

            // The CI's router: every park goes to host `h`, as the in-process
            // transport proves no key.
            let hosts = Hosts::new();
            let listener = runtime.listener();
            let bus = format!("zci-archive-{}", std::process::id());
            let _binding = listener.bind_inproc(&bus).unwrap();
            {
                let hosts = hosts.clone();
                parks(
                    listener.replier(ROUTE_PARK_PATH).unwrap(),
                    move |_, park, request, from| hosts.park("h".to_owned(), request, from, park),
                );
            }

            // The shim of terminal 1: a recorder published on a server of
            // its own, served on every exchange its host parks.
            let recorder = Arc::new(Mutex::new(
                Recorder::create(
                    MemStore::default(),
                    LogId([5; 16]),
                    Dimensions { cols: 80, rows: 4 },
                    0,
                    Options::default(),
                )
                .unwrap(),
            ));
            let shim = Arc::new(Server::detached(&runtime, |_, _, _| None));
            let session = shim.publish("1", Arc::clone(&recorder), SizePolicy::Latest);
            let url = format!("weida+inproc://{bus}{ROUTE_PARK_PATH}");
            let parking = runtime.requester(Trust::by_address());
            parking.connect(&url).await.unwrap();
            let backend = Backend::Host {
                alias: "h".to_owned(),
                addresses: Vec::new(),
                users: vec!["zeughaus".to_owned()],
                build: 0,
            };
            let served = Arc::clone(&shim);
            let _parker = park(
                parking,
                url,
                Park {
                    major: ROUTE_MAJOR,
                    backend,
                },
                2,
                move |_, pending| {
                    let served = Arc::clone(&served);
                    tokio::spawn(async move {
                        let Duplex { to, from } = pending.accept().await.unwrap();
                        served
                            .serve_stream(from, to, None, kraxn_weida::Access::View)
                            .await;
                    });
                },
            );

            let (scheduler, reports) = std::sync::mpsc::channel();
            let archive = Arc::new(Archive::new(
                state.clone(),
                config,
                Server::detached(&runtime, |_, _, _| None),
                hosts,
                "sha256:ci".to_owned(),
                scheduler,
                tokio::runtime::Handle::current(),
            ));
            let (orders, received) = mpsc::unbounded_channel();
            tokio::spawn(Arc::clone(&archive).run(received));
            let live = LiveRoute {
                host: HOST.to_owned(),
                user: "zeughaus".to_owned(),
                terminal: 1,
            };
            let run = "view.1.build".to_owned();
            orders
                .send(Order::FollowJob {
                    run: run.clone(),
                    live,
                })
                .unwrap();

            {
                let mut recorder = lock(&recorder);
                let mut out = Output::default();
                let from = recorder.position();
                recorder
                    .output(1_000_000, b"hello\r\narchive\r\n", &mut out)
                    .unwrap();
                session.output(from, &out, recorder.history_start()..recorder.row_count());
                recorder.finish(2_000_000).unwrap();
            }
            session.changed();

            // The scheduler hears of the end once the archive holds it.
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            loop {
                match reports.try_recv() {
                    Ok(Msg::Archived { run: archived }) => {
                        assert_eq!(archived, run);
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        assert!(std::time::Instant::now() < deadline, "the end was archived");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
            let dir = transcript_dir(&state, "view", 1, "build").join("log");
            let reader = Reader::open(DirStore::new(&dir)).unwrap();
            assert!(reader.finished().unwrap().is_some());
            let rows = reader
                .row_records(reader.history_start().unwrap()..reader.row_count().unwrap())
                .unwrap();
            let text: Vec<String> = rows.iter().map(|r| r.row.text()).collect();
            assert_eq!(text[..2], ["hello", "archive"]);

            // An editor views it, published while followed or stored after.
            archive.publish(&run, &dir).unwrap();
            let mut view = View::join(
                &runtime,
                &Editor(Arc::clone(&archive)),
                &run,
                Target::NATIVE,
                100,
                None,
                kraxn_weida::Access::View,
            )
            .await
            .unwrap();
            let first = tokio::time::timeout(Duration::from_secs(5), view.next())
                .await
                .unwrap();
            assert!(matches!(first, Some(Down::Restore { .. })), "{first:?}");
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

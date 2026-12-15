//! Jobs of this worker: the [`ProcessHost`] the `job` plugin executes
//! through, and the `/hold` service that stops it starting new ones.
//!
//! A run is a terminal the host's daemon starts for this user. It has no
//! pane until an editor opens one while the run goes, its log lives in the
//! terminal's shim (and, for a CI job, in the CI's archive), and its exit
//! record and artifacts are written to `<state-dir>/runs/<id>/` here. The
//! terminal ends with the program, whatever its exit code.
//!
//! Run ids come from [`RunDirs`], numbered past what the state directory
//! holds, so a restarted worker cannot hand out an id whose directory
//! already holds someone else's run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use zeughaus_job::{JobSpec, ProcessHost, RunExit, RunHandle, RunKind, record_run_end};
use zeughaus_link::daemon::{
    CloseRequest, DAEMON_CLOSE_PATH, DAEMON_SPAWN_PATH, DAEMON_WAIT_PATH, Placement, SecretDocs,
    SizePolicy, SpawnReply, SpawnRequest, WaitRequest,
};
use zeughaus_link::{ActivityKind, HoldReply, HoldRequest, MAX_HOLD_BYTES};

use crate::local::Daemon;
use crate::parked::Exchange;
use crate::runs::{RunActivity, RunDirs, read_activity, write_activity};

/// A run's grid. ConPTY renders the screen and hard-wraps every line at this
/// width in the bytes it emits, so a log keeps a line whole only up to it; a
/// Unix PTY passes the bytes through either way. Programs that size their
/// output to the terminal (rustc diagnostics through cargo) get the width
/// too.
const RUN_COLS: u16 = 500;
const RUN_ROWS: u16 = 24;

/// Prunable runs (successful ones) kept on disk beyond which older ones are
/// deleted when a new run starts. Failed runs, and runs that never wrote an
/// exit record (still live, or cut short), are never pruned: those are the
/// ones someone comes back to.
pub const DEFAULT_KEEP_RUNS: usize = 50;

/// The terminals runs go in: what the host's daemon does for this user.
pub trait Terminals: Send + Sync {
    /// Starts one; answers its id.
    fn spawn(&self, request: SpawnRequest) -> Result<u64, String>;
    /// Waits until its child ended.
    fn wait(&self, terminal: u64) -> Result<zeughaus_link::daemon::RunExit, String>;
    /// Ends it.
    fn close(&self, terminal: u64) -> Result<(), String>;
}

/// [`Terminals`] through the daemon's local API, for the threads that run
/// jobs: each call runs on the worker's async runtime and is waited for.
pub struct DaemonTerminals {
    pub daemon: Arc<Daemon>,
    pub handle: tokio::runtime::Handle,
}

impl DaemonTerminals {
    fn call<Req, Resp>(&self, path: &'static str, request: Req) -> Result<Resp, String>
    where
        Req: serde::Serialize + Send + Sync + 'static,
        Resp: serde::de::DeserializeOwned + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let daemon = Arc::clone(&self.daemon);
        self.handle.spawn(async move {
            let _ = tx.send(daemon.call(path, &request).await);
        });
        rx.recv()
            .map_err(|_| format!("{path}: the worker is shutting down"))?
    }
}

impl Terminals for DaemonTerminals {
    fn spawn(&self, request: SpawnRequest) -> Result<u64, String> {
        self.call::<_, SpawnReply>(DAEMON_SPAWN_PATH, request)
            .map(|reply| reply.terminal)
    }

    fn wait(&self, terminal: u64) -> Result<zeughaus_link::daemon::RunExit, String> {
        self.call(DAEMON_WAIT_PATH, WaitRequest { terminal })
    }

    fn close(&self, terminal: u64) -> Result<(), String> {
        self.call(DAEMON_CLOSE_PATH, CloseRequest { terminal })
    }
}

/// The worker's side of the job plugin's host trait.
pub struct JobHost {
    terminals: Arc<dyn Terminals>,
    runs: Arc<RunDirs>,
    /// Held: start nothing new, let the live runs finish.
    held: AtomicBool,
    /// A maintenance task runs: counts as held, so no CI job or graph job
    /// starts while a toolchain may be replaced under it.
    maintaining: AtomicBool,
    /// Runs started here that have not been waited to their end.
    ///
    /// Shared with each run's handle rather than kept in the struct alone: the
    /// handle is what observes the end of a run, and stopping waits on this
    /// count.
    live: Arc<AtomicU32>,
    /// The terminal of every live run, by run directory.
    running: Arc<Mutex<HashMap<PathBuf, u64>>>,
}

impl JobHost {
    pub fn new(terminals: Arc<dyn Terminals>, runs: Arc<RunDirs>) -> JobHost {
        JobHost {
            terminals,
            runs,
            held: AtomicBool::new(false),
            maintaining: AtomicBool::new(false),
            live: Arc::new(AtomicU32::new(0)),
            running: Arc::default(),
        }
    }

    pub fn hold(&self, held: bool) {
        self.held.store(held, Ordering::SeqCst);
    }

    pub fn set_maintaining(&self, on: bool) {
        self.maintaining.store(on, Ordering::SeqCst);
    }

    pub fn live_runs(&self) -> u32 {
        self.live.load(Ordering::SeqCst)
    }

    /// Takes over the runs a previous worker started and did not see end:
    /// their terminals outlived it in their shims, and when they end, their
    /// exit record and artifacts are written here. The node that started
    /// them is gone with that worker, so its `ok`/`failed` pins do not fire
    /// for them. They count as live, so a draining stop waits for them too.
    pub fn adopt_runs(&self) {
        for run_dir in self.run_dirs() {
            if run_dir.join("exit").exists() {
                continue;
            }
            let Some(activity) = read_activity(&run_dir) else {
                continue;
            };
            let handle = self.handle(run_dir.clone(), activity.terminal);
            eprintln!("[worker] adopted run {}", run_dir.display());
            std::thread::spawn(move || {
                let exit = handle.wait();
                let record = |started, cwd: Option<&Path>, artifacts: &[String]| {
                    record_run_end(&run_dir, exit, started, cwd, artifacts)
                };
                if let Err(e) = record(
                    activity.started,
                    activity.cwd.as_deref(),
                    &activity.artifacts,
                ) {
                    eprintln!("[worker] adopted run {}: {e}", run_dir.display());
                }
            });
        }
    }

    /// Ends the run in `run_dir` by closing its terminal, which kills the
    /// child; the run's wait then reports it as killed.
    pub fn kill_run(&self, run_dir: &Path) -> Result<(), String> {
        let terminal = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_dir)
            .copied()
            .ok_or_else(|| format!("no live terminal for {}", run_dir.display()))?;
        self.terminals.close(terminal)
    }

    /// Whether a terminal of this worker holds the run in `run_dir`: one it
    /// started or adopted.
    pub fn has_run(&self, run_dir: &Path) -> bool {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(run_dir)
    }

    /// Every numeric directory under `<state-dir>/runs`.
    pub fn run_dirs(&self) -> Vec<PathBuf> {
        self.runs
            .ids()
            .into_iter()
            .map(|id| self.runs.dir(id))
            .collect()
    }

    /// Starts a run of the CI: its terminal never shows `masks`, and the CI
    /// whose fingerprint `archive` is keeps its log. Answers the run and its
    /// terminal, which the CI follows.
    pub fn spawn_ci(
        &self,
        spec: JobSpec,
        masks: Vec<String>,
        archive: String,
    ) -> Result<(Box<dyn RunHandle>, u64), String> {
        self.start(spec, masks, Some(archive))
    }

    /// Starts a run like [`ProcessHost::spawn`] and also answers its
    /// terminal, which outlives the run with its log until it is closed.
    pub fn spawn_kept(&self, spec: JobSpec) -> Result<(Box<dyn RunHandle>, u64), String> {
        self.start(spec, Vec::new(), None)
    }

    /// Closes `terminal`, and its log with it; a child still running in it
    /// is ended.
    pub fn close_terminal(&self, terminal: u64) -> Result<(), String> {
        self.terminals.close(terminal)
    }

    fn start(
        &self,
        spec: JobSpec,
        masks: Vec<String>,
        archive: Option<String>,
    ) -> Result<(Box<dyn RunHandle>, u64), String> {
        let request = spawn_request(&spec, masks, archive);
        let terminal = self.terminals.spawn(request)?;
        let activity = RunActivity {
            kind: activity_kind(spec.kind),
            label: spec.label.clone(),
            terminal,
            started: spec.started,
            cwd: spec.cwd.clone(),
            artifacts: spec.artifacts.clone(),
        };
        if let Err(e) = write_activity(&spec.run_dir, &activity) {
            eprintln!("[worker] {e}");
        }
        Ok((self.handle(spec.run_dir, terminal), terminal))
    }

    /// The handle of a live run; it counts as live until waited for.
    fn handle(&self, run_dir: PathBuf, terminal: u64) -> Box<dyn RunHandle> {
        self.live.fetch_add(1, Ordering::SeqCst);
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_dir.clone(), terminal);
        Box::new(Run {
            terminals: Arc::clone(&self.terminals),
            terminal,
            live: LiveGuard {
                live: Arc::clone(&self.live),
                running: Arc::clone(&self.running),
                run_dir,
            },
        })
    }
}

/// What the daemon is asked to start for `spec`.
fn spawn_request(spec: &JobSpec, masks: Vec<String>, archive: Option<String>) -> SpawnRequest {
    let mut env = spec.env.clone();
    env.push((
        "ZEUGHAUS_RUN_DIR".to_string(),
        spec.run_dir.to_string_lossy().into_owned(),
    ));
    // A run nobody in an editor started would otherwise sit unseen among the
    // detached terminals, so a triggered run gets a tab in the locked group.
    // One an editor pressed is opened from its node by whoever wants to look,
    // a CI job is watched through the CI's transcript, and maintenance runs
    // unseen.
    let placement = match spec.kind {
        RunKind::Trigger => Placement::Triggered,
        RunKind::CiJob | RunKind::Job | RunKind::Maintenance => Placement::Detached,
    };
    SpawnRequest {
        kind: activity_kind(spec.kind),
        label: spec.label.clone(),
        program: spec.program.clone(),
        args: spec.args.clone(),
        cwd: spec
            .cwd
            .as_ref()
            .map(|cwd| cwd.to_string_lossy().into_owned()),
        env,
        cols: RUN_COLS,
        rows: RUN_ROWS,
        size: SizePolicy::Fixed,
        placement,
        masks,
        archive,
        secrets: SecretDocs::None,
    }
}

/// What a run's kind is as activity.
fn activity_kind(kind: RunKind) -> ActivityKind {
    match kind {
        RunKind::Job => ActivityKind::Job,
        RunKind::Trigger => ActivityKind::Trigger,
        RunKind::CiJob => ActivityKind::CiJob,
        RunKind::Maintenance => ActivityKind::Maintenance,
    }
}

impl ProcessHost for JobHost {
    fn held(&self) -> bool {
        self.held.load(Ordering::SeqCst) || self.maintaining.load(Ordering::SeqCst)
    }

    fn new_run_dir(&self) -> Result<PathBuf, String> {
        self.runs.create().map(|(_, dir)| dir)
    }

    fn spawn(&self, spec: JobSpec) -> Result<Box<dyn RunHandle>, String> {
        self.start(spec, Vec::new(), None).map(|(handle, _)| handle)
    }
}

/// Takes a run off the live count and the running set however its wait
/// ended, panic included: a count left standing would make a draining worker
/// wait forever.
struct LiveGuard {
    live: Arc<AtomicU32>,
    running: Arc<Mutex<HashMap<PathBuf, u64>>>,
    run_dir: PathBuf,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.run_dir);
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A started run, waited for on a thread of its own.
struct Run {
    terminals: Arc<dyn Terminals>,
    terminal: u64,
    live: LiveGuard,
}

impl RunHandle for Run {
    fn wait(self: Box<Self>) -> RunExit {
        let Run {
            terminals,
            terminal,
            live: _guard,
        } = *self;
        match terminals.wait(terminal) {
            Ok(exit) => RunExit {
                code: exit.code,
                killed: exit.killed,
            },
            // The daemon cannot say: the terminal is gone without an end,
            // which is what a kill looks like from here.
            Err(e) => {
                eprintln!("[worker] terminal {terminal}: {e}");
                RunExit {
                    code: None,
                    killed: true,
                }
            }
        }
    }
}

/// Answers one hold request: sets the flag and reports what the worker is
/// doing. The reply carries the live run count because "held" alone does
/// not answer the question that is actually being asked -- whether it is
/// safe to stop this process.
pub async fn serve_hold(mut exchange: Exchange, host: Arc<JobHost>) {
    let payload = match exchange.request(MAX_HOLD_BYTES).await {
        Ok(payload) => payload,
        Err(e) => {
            eprintln!("[worker] unreadable hold request: {e}");
            return;
        }
    };
    let Some(hold) = HoldRequest::decode(&payload) else {
        eprintln!(
            "[worker] refused a malformed hold request ({} bytes)",
            payload.len()
        );
        return;
    };
    host.hold(hold.held);
    let reply = HoldReply {
        held: host.held(),
        live_runs: host.live_runs(),
    };
    eprintln!(
        "[worker] {} ({} live)",
        if reply.held { "held" } else { "released" },
        reply.live_runs
    );
    if let Err(e) = exchange.reply(&reply.encode()).await {
        eprintln!("[worker] cannot write a hold reply: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: RunKind) -> JobSpec {
        JobSpec {
            label: "build".to_owned(),
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "true".to_owned()],
            env: vec![("A".to_owned(), "1".to_owned())],
            cwd: Some(PathBuf::from("/work")),
            run_dir: PathBuf::from("/state/runs/7"),
            started: 5,
            artifacts: Vec::new(),
            kind,
        }
    }

    #[test]
    fn a_run_asks_for_a_wide_fixed_terminal_placed_by_what_started_it() {
        let request = spawn_request(&spec(RunKind::Trigger), Vec::new(), None);
        assert_eq!(
            (request.cols, request.rows, request.size),
            (500, 24, SizePolicy::Fixed)
        );
        assert_eq!(request.placement, Placement::Triggered);
        assert_eq!(request.kind, ActivityKind::Trigger);
        assert_eq!(request.cwd.as_deref(), Some("/work"));
        assert!(
            request
                .env
                .contains(&("ZEUGHAUS_RUN_DIR".to_owned(), "/state/runs/7".to_owned()))
        );
        for kind in [RunKind::Job, RunKind::CiJob, RunKind::Maintenance] {
            let request = spawn_request(&spec(kind), Vec::new(), None);
            assert_eq!(request.placement, Placement::Detached);
        }
        let ci = spawn_request(
            &spec(RunKind::CiJob),
            vec!["s3cr3t".to_owned()],
            Some("sha256:ci".to_owned()),
        );
        assert_eq!(ci.masks, ["s3cr3t"]);
        assert_eq!(ci.archive.as_deref(), Some("sha256:ci"));
        assert_eq!(ci.secrets, SecretDocs::None);
    }

    /// Tests that touch the filesystem: the integration tier.
    mod io {
        use super::super::*;

        use std::sync::Mutex;

        use zeughaus_core::{DomainPlugin, InputSet, NodeContext, NodeId, Press, Value};
        use zeughaus_job::JobPlugin;

        /// Terminals that end at once with `code`.
        #[derive(Default)]
        struct Ending {
            code: i32,
            spawned: Mutex<Vec<SpawnRequest>>,
        }

        impl Terminals for Ending {
            fn spawn(&self, request: SpawnRequest) -> Result<u64, String> {
                let mut spawned = self.spawned.lock().unwrap();
                spawned.push(request);
                Ok(spawned.len() as u64)
            }

            fn wait(&self, _: u64) -> Result<zeughaus_link::daemon::RunExit, String> {
                Ok(zeughaus_link::daemon::RunExit {
                    code: Some(self.code),
                    killed: false,
                })
            }

            fn close(&self, _: u64) -> Result<(), String> {
                Ok(())
            }
        }

        fn fresh_state_dir(name: &str) -> PathBuf {
            let dir =
                std::env::temp_dir().join(format!("zeughaus-jobs-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            dir
        }

        fn press(plugin: &JobPlugin) -> Result<Option<Box<dyn zeughaus_core::AsyncWork>>, String> {
            let mut node = plugin.create_node("job.run").unwrap();
            node.set_parameter("command", Value::new("/bin/true".to_string()))
                .unwrap();
            node.set_parameter("fire", Value::new(Press::default()))
                .unwrap();
            let mut ctx = NodeContext::new(NodeId(1));
            node.execute(&InputSet::new(), &mut ctx)
                .map_err(|e| e.to_string())?;
            Ok(ctx.take_deferred())
        }

        #[test]
        fn a_failed_run_records_its_code_and_its_terminal() {
            let state_dir = fresh_state_dir("record");
            let terminals = Arc::new(Ending {
                code: 3,
                ..Ending::default()
            });
            let host = Arc::new(JobHost::new(
                Arc::clone(&terminals) as Arc<dyn Terminals>,
                Arc::new(RunDirs::new(&state_dir, DEFAULT_KEEP_RUNS)),
            ));
            let plugin = JobPlugin::new(Arc::clone(&host) as Arc<dyn ProcessHost>);
            let outputs = press(&plugin)
                .unwrap()
                .expect("a run is deferred")
                .run()
                .expect("the run completes");
            assert_eq!(outputs["failed"].downcast_ref::<i64>(), Some(&3));
            let run_dir = state_dir.join("runs").join("1");
            let exit = std::fs::read_to_string(run_dir.join("exit")).unwrap();
            assert!(exit.starts_with("code=3\nkilled=false\n"), "{exit:?}");
            let activity = read_activity(&run_dir).expect("activity.json");
            assert_eq!((activity.kind, activity.terminal), (ActivityKind::Job, 1));
            assert_eq!(host.live_runs(), 0);
            assert!(!host.has_run(&run_dir));
            let _ = std::fs::remove_dir_all(&state_dir);
        }

        #[test]
        fn a_held_host_starts_nothing() {
            let state_dir = fresh_state_dir("held");
            let terminals = Arc::new(Ending::default());
            let host = Arc::new(JobHost::new(
                Arc::clone(&terminals) as Arc<dyn Terminals>,
                Arc::new(RunDirs::new(&state_dir, DEFAULT_KEEP_RUNS)),
            ));
            host.hold(true);
            let plugin = JobPlugin::new(Arc::clone(&host) as Arc<dyn ProcessHost>);
            let Err(err) = press(&plugin) else {
                panic!("a held host must refuse the run");
            };
            assert!(err.contains("held"), "was: {err}");
            assert!(terminals.spawned.lock().unwrap().is_empty());
            assert!(!state_dir.join("runs").exists());
        }
    }
}

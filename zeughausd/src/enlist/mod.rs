//! A runner enlisted into a CI: the executor half of the enlist protocol.
//!
//! The CI (`zeughaus-ci`) decides which job runs where; this worker runs what
//! it is assigned, as jobs of its own [`JobHost`](crate::jobs::JobHost), in
//! terminals the host's daemon starts and the CI follows and archives.
//! Everything a run needs to survive a restart of this process or of the
//! connection is on disk under `<state-dir>/ci/`: the assignment of every
//! started run (`assigned/<run>.json`), its artifacts, the mirrors and the
//! workspaces.
//!
//! Artifacts are kept on the runner that produced them (`artifacts/<run>`,
//! moved out of the run's directory) until the CI sends `DropArtifacts`; a
//! consumer on another runner gets them through the CI, which keeps their
//! files by content. Each runner keeps a cache of the files it fetched
//! (`blobs/`, kept alive by the sets in `blob-sets/`), so a file it holds is
//! never fetched again. A consumer's copy of its inputs (`inputs/` in the run
//! directory, the guest's copy on a VM) goes with its run.
//!
//! The connection is the worker's to keep: it opens `/enlist` at the CI
//! through its host's daemon, which presents the host key and names this
//! user, says which runs it still knows, and opens again with a growing
//! delay when it is lost.
//!
//! * `config`: `enlist.toml`.
//! * `link`: the connection and the dispatch of what the CI sends.
//! * `run`: one assignment from staging to its end, and the restart of runs
//!   a previous process left.
//! * `control`: the clock of this runner: machine status and the VM timeout.
//! * `artifacts`: the artifact sets that cross to and from the CI, by content.
//! * `prefetch`: the sets fetched before their job is assigned.
//! * `handoff`: the redemption of a job's secret hand-off.
//! * `launch`, `machine`, `git`, `cleanup`, `stage`: what a run is rendered
//!   from and housekeeping.

pub mod artifacts;
pub mod config;

mod cleanup;
mod control;
mod git;
mod handoff;
mod launch;
mod link;
mod machine;
mod prefetch;
mod run;
mod sessions;
mod stage;

pub use self::sessions::SessionHost;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use zeughaus_link::enlist::{Assignment, FromRunner, Offer, RunEnd};
use zeughaus_link::route::{Address, Service};
use zeughaus_route::Duplex;

use crate::jobs::JobHost;
use crate::local::Daemon;

use self::config::{EnlistConfig, MachineConfig};
use self::machine::Vm;

/// The half of an exchange this worker writes.
type Writer = Box<dyn AsyncWrite + Send + Unpin>;
/// The half of an exchange this worker reads.
type Reader = Box<dyn AsyncRead + Send + Unpin>;

/// The folder of a repository that holds its CI jobs.
pub const CI_DIR: &str = ".zeughaus-ci";

/// Seconds since the unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The `ci/` directory under the state directory.
pub fn ci_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("ci")
}

/// The assignments of started runs, one `<run>.json` each.
fn assigned_dir(state_dir: &Path) -> PathBuf {
    ci_dir(state_dir).join("assigned")
}

/// The artifact sets of finished runs, one directory per run id. A set
/// lives here, and only here, until the CI drops it.
pub fn artifacts_dir(state_dir: &Path) -> PathBuf {
    ci_dir(state_dir).join("artifacts")
}

/// The blob cache: every file this runner fetched, by its BLAKE3 root.
pub fn blobs_dir(state_dir: &Path) -> PathBuf {
    ci_dir(state_dir).join("blobs")
}

/// The sets whose files the blob cache keeps, one `<run>.set` each.
fn blob_sets_dir(state_dir: &Path) -> PathBuf {
    ci_dir(state_dir).join("blob-sets")
}

/// How long the blob cache keeps a set's files after it was last fetched.
const BLOB_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 86400);

fn mirror_dir(state_dir: &Path, repo: &str) -> PathBuf {
    ci_dir(state_dir)
        .join("mirrors")
        .join(format!("{repo}.git"))
}

/// A workspace's directory: `workspace` is `Place::workspace`, the one a
/// repository's jobs at a place share on this runner.
fn work_dir(state_dir: &Path, repo: &str, workspace: &str) -> PathBuf {
    ci_dir(state_dir).join("work").join(repo).join(workspace)
}

/// Scratch space: secrets where there is no tmpfs.
fn tmp_dir(state_dir: &Path) -> PathBuf {
    ci_dir(state_dir).join("tmp")
}

/// The queue to the CI of the connection that is up, and the name the CI
/// welcomed this runner under.
#[derive(Default)]
struct Link {
    /// Counts connections, so a thread that remembers what it sent on one
    /// knows when a new one makes that stale.
    generation: u64,
    tx: Option<mpsc::Sender<FromRunner>>,
    /// Empty before the first welcome.
    name: String,
}

/// What this process knows of one assigned run.
pub struct RunCtl {
    /// As persisted: without secrets and the fetch token.
    pub assignment: Assignment,
    /// The CI asked for the run to end before it started, or after.
    pub abort: AtomicBool,
    /// The CI is done with the run; its delivery thread ends.
    pub forgotten: AtomicBool,
    /// Milliseconds a machine job has run: the clock its timeout follows.
    pub active_millis: AtomicU64,
    /// The run directory, once the process runs.
    pub live: Mutex<Option<PathBuf>>,
    /// How it ended, once it did and its artifacts are kept.
    pub end: Mutex<Option<RunEnd>>,
    /// The run's hold on its workspace, from staging to its end.
    pub workspace: Mutex<Option<cleanup::WorkspaceClaim>>,
    /// The granted secret values, longest first, which the run's terminal
    /// never shows. Set once the hand-off is redeemed; never persisted.
    pub masks: OnceLock<Vec<String>>,
}

impl RunCtl {
    fn new(assignment: Assignment) -> RunCtl {
        RunCtl {
            assignment,
            abort: Default::default(),
            forgotten: Default::default(),
            active_millis: Default::default(),
            live: Mutex::new(None),
            end: Mutex::new(None),
            workspace: Mutex::new(None),
            masks: OnceLock::new(),
        }
    }

    /// The run directory while the process runs: set, and no end yet.
    pub fn running_in(&self) -> Option<PathBuf> {
        if lock(&self.end).is_some() {
            return None;
        }
        lock(&self.live).clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The executor: everything the connection, the runs and the clock share.
pub struct Executor {
    host: Arc<JobHost>,
    state_dir: PathBuf,
    /// This binary, which a host job's `inner.sh` runs `timeout` through.
    exe: PathBuf,
    config: EnlistConfig,
    /// `CI_CPUS` of a host job.
    cpus: u32,
    /// Whether `[containers]` is configured and the host's container engine
    /// answers.
    containers: bool,
    machines: BTreeMap<String, Arc<Vm>>,
    /// The host's daemon: the relay to the CI and the terminals of runs.
    daemon: Arc<Daemon>,
    /// The CI's fingerprint, which the daemon's relay is opened to.
    ci_node: String,
    /// Runs the async parts (artifact transfers) for the threads that
    /// execute a run.
    handle: tokio::runtime::Handle,
    runs: Mutex<HashMap<String, Arc<RunCtl>>>,
    link: Mutex<Link>,
    /// One lock per repository's mirror.
    mirrors: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The sets fetched for jobs that are not assigned yet.
    prefetches: prefetch::Prefetches,
    /// The raw blobs fetched sets are materialized from.
    blobs: zeughaus_blobs::Store,
    /// Opens agent sessions' terminals; `None` where none can run.
    agents: Option<Arc<dyn SessionHost>>,
    /// Serializes the changes of `<state-dir>/sessions.json`.
    sessions_lock: Mutex<()>,
    /// Serializes image housekeeping and `<state-dir>/ci/images.json`.
    images_lock: Mutex<()>,
    /// Which workspaces runs hold, so the budget sweep leaves them alone.
    workspaces: Arc<cleanup::WorkspaceClaims>,
}

/// Starts enlisting: the executor's threads and the connection task. Called
/// inside the worker's tokio runtime.
pub fn start(
    host: Arc<JobHost>,
    daemon: Arc<Daemon>,
    agents: Option<Arc<dyn SessionHost>>,
    config: EnlistConfig,
    state_dir: &Path,
    exe: PathBuf,
) -> Result<(), String> {
    let handle = tokio::runtime::Handle::try_current()
        .map_err(|e| format!("enlist needs the worker's async runtime: {e}"))?;
    let ci_node = zeughaus_route::client::url_fingerprint(&config.ci)
        .ok_or_else(|| {
            format!(
                "enlist.toml: ci {:?} names no sha256 fingerprint",
                config.ci
            )
        })?
        .to_owned();

    let engine = stage::Engine::host();
    let containers = config.containers.is_some() && stage::engine(engine, &["--version"]).is_ok();
    if config.containers.is_some() && !containers {
        eprintln!(
            "[enlist] [containers] is configured but {} does not answer; offering none",
            engine.program()
        );
    }
    let machines: BTreeMap<String, Arc<Vm>> = config
        .machines
        .iter()
        .map(|(name, machine)| {
            let MachineConfig::WindowsVm(vm) = machine;
            (name.clone(), Vm::new(name, vm.clone(), state_dir))
        })
        .collect();
    let cpus = config.cpus.unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(1))
    });
    let blobs_at = blobs_dir(state_dir);
    let blobs = zeughaus_blobs::Store::open(&blobs_at, false)
        .map_err(|e| format!("enlist: cannot open {}: {e}", blobs_at.display()))?;

    let executor = Arc::new(Executor {
        host,
        state_dir: state_dir.to_owned(),
        exe,
        config,
        cpus,
        containers,
        machines,
        daemon,
        ci_node,
        handle,
        runs: Mutex::new(HashMap::new()),
        link: Mutex::new(Link::default()),
        mirrors: Mutex::new(HashMap::new()),
        prefetches: prefetch::Prefetches::default(),
        blobs,
        agents,
        sessions_lock: Mutex::new(()),
        images_lock: Mutex::new(()),
        workspaces: Arc::default(),
    });
    // An earlier process fetched sets early for jobs it knew of; a job
    // assigned now fetches its inputs itself.
    if let Err(e) = cleanup::remove_tree(&prefetch::prefetch_dir(state_dir)) {
        eprintln!("[enlist] cannot empty the early fetches: {e}");
    }
    executor.sweep_blobs(std::time::Duration::ZERO);
    executor.recover();
    executor.recover_sessions();
    executor.sweep_inputs();
    control::spawn(&executor);
    tokio::spawn(link::keep(Arc::clone(&executor)));
    Ok(())
}

impl Executor {
    /// Opens `path` at the CI through the host's daemon, which presents the
    /// host key and names this user.
    async fn ci_exchange(&self, path: &str) -> Result<Duplex, String> {
        let to = Address {
            user: None,
            service: Service::Daemon,
        };
        self.daemon
            .open(Some(self.ci_node.clone()), to, path)
            .await
            .map_err(|(reason, message)| format!("{path} at the CI: {reason}: {message}"))
    }

    /// The CI's fingerprint, which archives the terminals of its jobs.
    fn archive(&self) -> String {
        self.ci_node.clone()
    }

    fn offer(&self) -> Offer {
        Offer {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpus: self.cpus,
            containers: self.containers,
            machines: self.machines.keys().cloned().collect(),
        }
    }

    fn ctl(&self, run: &str) -> Option<Arc<RunCtl>> {
        lock(&self.runs).get(run).cloned()
    }

    /// Keeps the blob cache within [`BLOB_KEEP`] and `blob_cache_gb`, leaving
    /// alone what is younger than `grace`.
    fn sweep_blobs(&self, grace: std::time::Duration) {
        let retention = zeughaus_blobs::Retention {
            keep: BLOB_KEEP,
            budget: self.config.blob_cache_gb << 30,
            grace,
        };
        let swept = zeughaus_blobs::sweep(&self.blobs, &blob_sets_dir(&self.state_dir), &retention);
        if swept.sets > 0 || swept.blobs > 0 {
            eprintln!(
                "[enlist] blob cache: removed {} sets, {} blobs, {} MB",
                swept.sets,
                swept.blobs,
                swept.bytes >> 20
            );
        }
    }

    /// The runs this process started, for `Hello`. A run that has ended is
    /// reported as still known and without its end: its log is delivered
    /// after the welcome and the end follows it, so the CI never reads the
    /// end of a run whose log it does not have yet.
    fn reports(&self) -> Vec<zeughaus_link::enlist::RunReport> {
        lock(&self.runs)
            .iter()
            .filter(|(_, ctl)| lock(&ctl.live).is_some())
            .map(|(run, _)| zeughaus_link::enlist::RunReport {
                run: run.clone(),
                end: None,
            })
            .collect()
    }

    /// Queues `message` for the CI. False when no connection is up or it
    /// ended meanwhile, in which case the message is dropped: what matters is
    /// re-sent after the next welcome. Blocks while the connection's queue is
    /// full, so it must not be called from an async task.
    fn send(&self, message: FromRunner) -> bool {
        let tx = lock(&self.link).tx.clone();
        tx.is_some_and(|tx| tx.blocking_send(message).is_ok())
    }

    /// The name the CI welcomed this runner under; empty before it did.
    fn runner_name(&self) -> String {
        lock(&self.link).name.clone()
    }

    fn generation(&self) -> Option<u64> {
        let link = lock(&self.link);
        link.tx
            .as_ref()
            .filter(|tx| !tx.is_closed())
            .map(|_| link.generation)
    }
}

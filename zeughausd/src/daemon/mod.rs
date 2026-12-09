//! `zeughausd serve`: one per host. It owns the host key and
//! `zeughausd.toml`, the local socket and the optional QUIC listener, the
//! exchanges parked at every configured CI, each served user's workspace and
//! activity, the start of shims and workers as their users, and the router
//! between all of them.
//!
//! Runs as root for every mapped user, or as one user for that user alone
//! (and always so on macOS and Windows).

pub mod authorize;
pub mod close;
pub mod config;
pub mod net;
pub mod router;
pub mod sessions;
pub mod spawn;
pub mod upstream;
pub mod users;
pub mod workspace;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use weida::{Runtime, RuntimeConfig};
use zeughaus_link::credentials;
use zeughaus_link::route::{ROUTE_OPEN_PATH, ROUTE_PARK_PATH, Service};
use zeughaus_route::Pool;
use zeughaus_route::client::LocalInfo;

use config::{Config, Mode};
use sessions::UserHost;
use spawn::Spawner;
use users::User;

/// The key a backend parks under: its user and service.
pub type Key = (String, Service);

/// What every part of the daemon shares.
pub struct Shared {
    pub config: Config,
    pub root: bool,
    /// This host's fingerprint, `sha256:<hex>`.
    pub fingerprint: String,
    pub alias: String,
    /// The local socket's URL, `weida+unix://<path>/` or a pipe URL, which
    /// shims and workers connect to.
    pub socket: String,
    pub runtime: Runtime,
    /// The exchanges shims and workers parked here.
    pub pool: Pool<Key>,
    pub spawner: Spawner,
    /// `zeughaus-cli`, for the work shells of projects.
    pub cli: PathBuf,
    /// This binary's build, as `Park` reports it.
    pub build: u64,
    /// The upward relay to the CIs.
    pub relays: upstream::Relays,
}

/// The daemon: what it shares and the users it serves.
pub struct Daemon {
    pub shared: Arc<Shared>,
    pub users: BTreeMap<String, Arc<UserHost>>,
    /// When each user's worker was last asked to restart into this build.
    pub restarts_asked: std::sync::Mutex<BTreeMap<String, std::time::Instant>>,
}

impl Daemon {
    /// The served user whose uid this is.
    pub fn user_of_uid(&self, uid: u32) -> Option<&Arc<UserHost>> {
        self.users.values().find(|host| host.user().uid == uid)
    }
}

/// How long a worker's park may be missing before it is started again.
const WORKER_MISSING: Duration = Duration::from_secs(30);
/// How often the workers' parks are looked at.
const WORKER_CHECK: Duration = Duration::from_secs(5);
/// Set in the environment of a daemon that `exec`ed itself: its workers
/// still run and park again by themselves.
const REEXEC_ENV: &str = "ZEUGHAUSD_REEXEC";

const USAGE: &str = "usage: zeughausd serve [--state-dir <dir>] [--config <file>]";

/// `zeughausd serve [--state-dir D] [--config F]`.
pub fn main(args: &[String]) -> ExitCode {
    let mut state_dir = None;
    let mut config_path = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--state-dir" => &mut state_dir,
            "--config" => &mut config_path,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        };
        let Some(value) = it.next() else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        *slot = Some(PathBuf::from(value));
    }
    let root = users::is_root();
    let state_dir = state_dir.unwrap_or_else(|| default_state_dir(root));
    let config_path = config_path.unwrap_or_else(|| state_dir.join("zeughausd.toml"));
    match serve(root, &state_dir, &config_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[daemon] {e}");
            ExitCode::FAILURE
        }
    }
}

/// `/var/lib/zeughausd` for root, else `<state-dir>/zeughausd` of the
/// user's own state directory.
pub fn default_state_dir(root: bool) -> PathBuf {
    if root {
        PathBuf::from("/var/lib/zeughausd")
    } else {
        credentials::state_dir().join("zeughausd")
    }
}

/// The state directory a user's worker keeps its graphs, runs and keys in:
/// the user's own, as their processes resolve it.
fn worker_state_dir(root: bool, user: &User) -> PathBuf {
    if root {
        credentials::state_dir_from(|key| (key == "HOME").then(|| user.home.clone().into()))
    } else {
        credentials::state_dir()
    }
}

fn serve(root: bool, state_dir: &Path, config_path: &Path) -> Result<(), String> {
    let own = users::current().ok_or("this process's user is not in the user database")?;
    let mode = if root {
        Mode::Root
    } else {
        Mode::User(own.name.clone())
    };
    let config = config::load(config_path, &mode, |name| users::by_name(name).is_some())?;
    create_state_dir(state_dir, root)?;
    let _lock = lock(state_dir)?;
    let identity = credentials::host_identity(state_dir)?;
    // Writing the key makes the directory owner-only; a root daemon's has to
    // stay readable, since its `local.json` is every user's way to the socket.
    create_state_dir(state_dir, root)?;
    let fingerprint = identity
        .fingerprint()
        .map_err(|e| format!("cannot fingerprint the host identity: {e}"))?
        .to_string();
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate this binary: {e}"))?;
    let cli = sibling_or_path(&exe, "zeughaus-cli");
    // A build on trial counts this start, and one that failed to come up
    // too often is replaced by the previous build here, before anything is
    // bound.
    zeughaus_update::boot(state_dir, &exe, zeughaus_update::Product::Daemon);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("zeughausd")
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))?;
    let _enter = rt.enter();
    let runtime = Runtime::new(RuntimeConfig::default()).map_err(|e| format!("weida: {e}"))?;
    let listener = runtime.listener();
    let open = listener
        .replier(ROUTE_OPEN_PATH)
        .map_err(|e| format!("{ROUTE_OPEN_PATH}: {e}"))?;
    let park = listener
        .replier(ROUTE_PARK_PATH)
        .map_err(|e| format!("{ROUTE_PARK_PATH}: {e}"))?;
    let (local_binding, socket) = net::bind_local(&listener, state_dir, root, &own.name)?;
    let quic = rt.block_on(net::bind_quic(&listener, &config, &identity))?;

    // Every user a key or a CI reaches, and in user mode the user itself.
    let mut names = config.users();
    if !root && !names.contains(&own.name) {
        names.push(own.name.clone());
    }
    let shared = Arc::new(Shared {
        alias: config.alias.clone(),
        config,
        root,
        fingerprint: fingerprint.clone(),
        socket: socket.clone(),
        runtime: runtime.clone(),
        pool: Pool::new(),
        spawner: Spawner::new(exe.clone(), spawn::How::detect(root)),
        cli,
        build: zeughaus_update::manifest::own_build(),
        relays: upstream::Relays::new(identity.clone()),
    });
    let mut served = BTreeMap::new();
    for name in names {
        let user = users::by_name(&name).ok_or_else(|| format!("no user {name:?}"))?;
        let dir = state_dir.join("users").join(&name);
        let worker_state = worker_state_dir(root, &user);
        let host = UserHost::new(Arc::clone(&shared), user, dir, worker_state)?;
        served.insert(name, host);
    }
    let daemon = Arc::new(Daemon {
        shared: Arc::clone(&shared),
        users: served,
        restarts_asked: Default::default(),
    });
    router::serve(&daemon, open, park);
    for host in daemon.users.values() {
        host.start();
    }
    net::write_local(
        state_dir,
        &LocalInfo {
            fingerprint,
            alias: shared.alias.clone(),
            socket: socket.clone(),
        },
    )?;
    let _upstream = upstream::start(&daemon);
    supervise_workers(&daemon);
    let updated = Arc::new(tokio::sync::Notify::new());
    {
        let updated = Arc::clone(&updated);
        let dir = state_dir.to_owned();
        zeughaus_update::start(
            state_dir,
            exe.clone(),
            zeughaus_update::Product::Daemon,
            Box::new(|| true),
            Box::new(move || updated.notify_one()),
            Box::new(move |from: &Path| crate::install::refresh(&dir, from)),
        );
    }
    eprintln!(
        "[daemon] {} serves {} at {socket}",
        shared.alias,
        daemon.users.keys().cloned().collect::<Vec<_>>().join(", ")
    );

    let stop = rt.block_on(wait_for_signal(&updated));
    for host in daemon.users.values() {
        host.save();
    }
    drop((quic, local_binding));
    match stop {
        Signal::Restart => restart(&exe),
        Signal::Stop => Ok(()),
    }
}

/// Starts each user's worker, and again when its parks have been missing
/// for [`WORKER_MISSING`]. A daemon that `exec`ed itself waits that long
/// first: its workers still run.
fn supervise_workers(daemon: &Arc<Daemon>) {
    let reexec = std::env::var_os(REEXEC_ENV).is_some();
    for (name, host) in &daemon.users {
        let shared = Arc::clone(&daemon.shared);
        let key: Key = (name.clone(), Service::Worker);
        let host = Arc::clone(host);
        tokio::spawn(async move {
            let start = || {
                let (shared, host) = (Arc::clone(&shared), Arc::clone(&host));
                // `systemd-run` is a process to wait for.
                tokio::task::spawn_blocking(move || {
                    let user = host.user();
                    let args = spawn::worker_args(&shared.socket, host.worker_state_dir());
                    match shared.spawner.spawn_as(user, &args, spawn::WORKER_UNIT) {
                        Ok(()) => eprintln!("[daemon] started the worker of {}", user.name),
                        Err(e) => {
                            eprintln!("[daemon] cannot start the worker of {}: {e}", user.name)
                        }
                    }
                });
            };
            let mut seen = tokio::time::Instant::now();
            if !reexec {
                start();
            }
            let mut tick = tokio::time::interval(WORKER_CHECK);
            loop {
                tick.tick().await;
                let now = tokio::time::Instant::now();
                if shared.pool.parked(&key) > 0 {
                    seen = now;
                } else if now.duration_since(seen) >= WORKER_MISSING {
                    start();
                    seen = now;
                }
            }
        });
    }
}

enum Signal {
    Restart,
    Stop,
}

/// A stop (Ctrl-C, `SIGTERM`) or a restart (`SIGUSR1`, or the updater once
/// it installed a new build).
async fn wait_for_signal(updated: &tokio::sync::Notify) -> Signal {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut terminate), Ok(mut usr1)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::user_defined1()),
        ) else {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return Signal::Stop,
                () = updated.notified() => return Signal::Restart,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => Signal::Stop,
            _ = terminate.recv() => Signal::Stop,
            _ = usr1.recv() => Signal::Restart,
            () = updated.notified() => Signal::Restart,
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => Signal::Stop,
            () = updated.notified() => Signal::Restart,
        }
    }
}

/// Replaces this process with `exe`, same arguments; shims and workers park
/// again through weida's redial.
#[cfg(unix)]
fn restart(exe: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    eprintln!("[daemon] restarting");
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(REEXEC_ENV, "1")
        .exec();
    Err(format!("restart failed: {e}"))
}

/// Windows: the service's loop starts the binary again.
#[cfg(not(unix))]
fn restart(_exe: &Path) -> Result<(), String> {
    eprintln!("[daemon] restarting");
    Ok(())
}

/// Readable by everyone as root (`local.json` tells every user's clients
/// where the socket is), by the user alone otherwise. Windows keeps the
/// directory's inherited ACL.
#[cfg_attr(not(unix), allow(unused_variables))]
fn create_state_dir(dir: &Path, root: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if root { 0o755 } else { 0o700 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// Takes `<state-dir>/zeughausd.lock`: a second daemon on one state
/// directory would take the first one's shims.
fn lock(dir: &Path) -> Result<std::fs::File, String> {
    let path = dir.join("zeughausd.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(format!("another zeughausd serves {}", dir.display()))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// `name` beside `exe`, else as found on `PATH`.
pub fn sibling_or_path(exe: &Path, name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let sibling = exe.with_file_name(&file);
    if sibling.is_file() {
        sibling
    } else {
        PathBuf::from(OsString::from(file))
    }
}

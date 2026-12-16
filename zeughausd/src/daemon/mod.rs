//! `zeughausd serve`: one per host. It owns the host key and
//! `zeughausd.toml`, the local socket and the optional QUIC listener, the
//! exchanges parked at every configured CI, each served user's workspace and
//! activity, the start of shims and workers as their users, and the router
//! between all of them.
//!
//! Runs for every mapped user as root on Linux and as the Windows service
//! (LocalSystem, `--service`), or as one user for that user alone (and
//! always so on macOS).

pub mod authorize;
pub mod close;
pub mod config;
#[cfg(windows)]
pub mod log;
#[cfg(windows)]
pub mod logon;
pub mod net;
#[cfg(unix)]
pub mod nofile;
pub mod release_source;
pub mod router;
#[cfg(windows)]
pub mod service;
pub mod sessions;
pub mod spawn;
pub mod upstream;
pub mod users;
#[cfg(windows)]
pub mod win;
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
use zeughaus_route::client::{LocalInfo, SERVICE};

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
    /// `zh`, for the work shells of projects.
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
    /// The users this host serves.
    pub fn served(&self) -> impl Iterator<Item = &User> {
        self.users.values().map(|host| host.user())
    }
}

/// How long a worker's park may be missing before it is started again.
const WORKER_MISSING: Duration = Duration::from_secs(30);
/// How often the workers' parks are looked at.
const WORKER_CHECK: Duration = Duration::from_secs(5);
/// Set by a daemon that `exec`s itself to its process id, which `exec`
/// keeps: the new process's workers still run and park again by
/// themselves. Another id is a value some other daemon's restart left in an
/// environment this process inherited.
const REEXEC_ENV: &str = "ZEUGHAUSD_REEXEC";

/// What a daemon serves with.
pub struct Serve {
    /// Whether it serves every mapped user: root, or LocalSystem.
    pub root: bool,
    pub state_dir: PathBuf,
    pub config: PathBuf,
    /// The Windows service's name, which also names the pipe of a daemon
    /// that serves every user: `zeughausd` unless `--service` names another.
    pub name: String,
    /// This binary, resolved before anything can replace it: a restart
    /// executes this path.
    pub exe: PathBuf,
    /// Whether this process is a daemon that `exec`ed itself.
    pub reexec: bool,
}

/// `zeughausd serve`: `state_dir`, `config` and `service` are what
/// `--state-dir`, `--config` and `--service` named; `user_mode`, given by
/// `--user-mode`, serves this process's user alone even as root.
pub fn main(
    state_dir: Option<PathBuf>,
    config_path: Option<PathBuf>,
    service: Option<String>,
    user_mode: bool,
) -> ExitCode {
    let reexec = std::env::var(REEXEC_ENV).is_ok_and(|id| id == std::process::id().to_string());
    // Out of the environment, so nothing the daemon starts inherits it: its
    // workers and shims, and what runs in their terminals.
    // SAFETY: this is the process's only thread yet.
    unsafe { std::env::remove_var(REEXEC_ENV) };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("[daemon] cannot locate this binary: {e}");
            return ExitCode::FAILURE;
        }
    };
    let root = !user_mode && users::is_root();
    let name = service.clone().unwrap_or_else(|| SERVICE.to_owned());
    let state_dir = state_dir.unwrap_or_else(|| default_state_dir(root, &name));
    let serve = Serve {
        root,
        config: config_path.unwrap_or_else(|| state_dir.join("zeughausd.toml")),
        state_dir,
        name,
        exe,
        reexec,
    };
    #[cfg(windows)]
    if service.is_some() {
        return service::run(serve);
    }
    #[cfg(unix)]
    nofile::raise();
    let stopped = run(&serve, Controls::Signals).and_then(|signal| match signal {
        Signal::Restart => restart(&serve.exe),
        Signal::Stop => Ok(()),
    });
    match stopped {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[daemon] {e}");
            ExitCode::FAILURE
        }
    }
}

/// The daemon's state directory when `--state-dir` names none: as root
/// `/var/lib/zeughausd`, as the Windows service `name` its directory under
/// `%ProgramData%`, else `<state-dir>/zeughausd` of the user's own state
/// directory.
fn default_state_dir(root: bool, name: &str) -> PathBuf {
    if !root {
        return credentials::state_dir().join("zeughausd");
    }
    #[cfg(windows)]
    return zeughaus_route::client::service_state_dir(name);
    #[cfg(not(windows))]
    {
        let _ = name;
        zeughaus_route::client::system_state_dir()
    }
}

/// The state directory of the daemon this host installed, which the
/// updater keeps: on Windows the service's, else the one this user's daemon
/// would take.
pub fn installed_state_dir() -> PathBuf {
    #[cfg(windows)]
    return zeughaus_route::client::system_state_dir();
    #[cfg(not(windows))]
    return default_state_dir(users::is_root(), SERVICE);
}

/// The state directory a user's worker keeps its graphs, runs and keys in:
/// the user's own, as their processes resolve it. The Windows service takes
/// it from the user's logon, which also names their profile as their home.
fn worker_state_dir(shared: &Shared, user: &mut User) -> Result<PathBuf, String> {
    if !shared.root {
        return Ok(credentials::state_dir());
    }
    #[cfg(unix)]
    return Ok(credentials::state_dir_from(|key| {
        (key == "HOME").then(|| user.home.clone().into())
    }));
    #[cfg(windows)]
    {
        let session = shared.spawner.session(user)?;
        user.home = session.home.clone();
        Ok(session.state_dir.clone())
    }
}

/// Serves until a stop or a restart is asked for, and answers which.
fn run(serve: &Serve, controls: Controls) -> Result<Signal, String> {
    let Serve {
        root,
        state_dir,
        config: config_path,
        name: service,
        exe,
        reexec,
    } = serve;
    let root = *root;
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
    let cli = sibling_or_path(exe, "zh");
    // A build on trial counts this start, and one that failed to come up
    // too often is replaced by the previous build here, before anything is
    // bound.
    zeughaus_update::boot(state_dir, exe, zeughaus_update::Product::Daemon);
    #[cfg(windows)]
    if root {
        use windows_sys::Win32::Security::{
            SE_ASSIGNPRIMARYTOKEN_NAME, SE_BACKUP_NAME, SE_INCREASE_QUOTA_NAME, SE_RESTORE_NAME,
            SE_TCB_NAME,
        };
        // A logon without a password, loading a profile and starting a
        // process with another user's token; LocalSystem holds all of them.
        win::enable_privileges(&[
            SE_TCB_NAME,
            SE_ASSIGNPRIMARYTOKEN_NAME,
            SE_INCREASE_QUOTA_NAME,
            SE_BACKUP_NAME,
            SE_RESTORE_NAME,
        ])
        .map_err(|e| format!("cannot enable the privileges of the service: {e}"))?;
    }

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
    let (local_binding, socket) = net::bind_local(&listener, state_dir, root, &own.name, service)?;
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
        let mut user = users::by_name(&name).ok_or_else(|| format!("no user {name:?}"))?;
        let dir = state_dir.join("users").join(&name);
        let worker_state = worker_state_dir(&shared, &mut user)?;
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
        root,
    )?;
    let _upstream = upstream::start(&daemon);
    supervise_workers(&daemon, *reexec);
    let updated = Arc::new(tokio::sync::Notify::new());
    match shared.config.ci.first() {
        Some(ci) => {
            let source = release_source::CiSource::new(
                rt.handle().clone(),
                shared.runtime.requester(shared.relays.tls()),
                &ci.url,
            );
            let updated = Arc::clone(&updated);
            let dir = state_dir.to_owned();
            zeughaus_update::start(
                state_dir,
                exe.clone(),
                zeughaus_update::Product::Daemon,
                Box::new(source),
                Box::new(|| true),
                Box::new(move || updated.notify_one()),
                Box::new(move |from: &Path| crate::install::refresh(&dir, from)),
            );
        }
        None => eprintln!("[update] no [[ci]] in zeughausd.toml: not following a channel"),
    }
    eprintln!(
        "[daemon] {} serves {} at {socket}",
        shared.alias,
        daemon.users.keys().cloned().collect::<Vec<_>>().join(", ")
    );

    let stop = rt.block_on(wait_for_signal(&updated, controls));
    for host in daemon.users.values() {
        host.save();
    }
    drop((quic, local_binding));
    Ok(stop)
}

/// Starts each user's worker, and again when its parks have been missing
/// for [`WORKER_MISSING`]. A daemon that `exec`ed itself (`reexec`) waits
/// that long first: its workers still run.
fn supervise_workers(daemon: &Arc<Daemon>, reexec: bool) {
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
                    match shared.spawner.spawn_as(user, &args, spawn::Role::Worker) {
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

/// Why a daemon stops serving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// To start again: a new build, or a reload asked for.
    Restart,
    Stop,
}

/// Where stops and restarts come from.
pub enum Controls {
    /// The process's signals: Ctrl-C and `SIGTERM` stop, `SIGUSR1` restarts.
    Signals,
    /// The service manager's controls, as the service's handler passes
    /// them on.
    #[cfg(windows)]
    Service(tokio::sync::mpsc::UnboundedReceiver<Signal>),
}

/// A stop or a restart, from `controls` or from the updater once it
/// installed a new build.
async fn wait_for_signal(updated: &tokio::sync::Notify, controls: Controls) -> Signal {
    match controls {
        Controls::Signals => signals(updated).await,
        #[cfg(windows)]
        Controls::Service(mut asked) => tokio::select! {
            Some(signal) = asked.recv() => signal,
            () = updated.notified() => Signal::Restart,
        },
    }
}

async fn signals(updated: &tokio::sync::Notify) -> Signal {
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
    nofile::restore();
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(REEXEC_ENV, std::process::id().to_string())
        .exec();
    Err(format!("restart failed: {e}"))
}

/// Windows outside the service: whatever started the daemon starts it
/// again.
#[cfg(not(unix))]
fn restart(_exe: &Path) -> Result<(), String> {
    eprintln!("[daemon] restarting");
    Ok(())
}

/// Readable by everyone as root (`local.json` tells every user's clients
/// where the socket is), by the user alone otherwise. The Windows service's
/// is LocalSystem's and the administrators' alone, `local.json` excepted;
/// a daemon of one user on Windows keeps the inherited ACL of its user's
/// directory.
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn create_state_dir(dir: &Path, root: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if root { 0o755 } else { 0o700 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", dir.display()))?;
    }
    #[cfg(windows)]
    if root {
        win::set_dacl(dir, win::STATE_DIR_SDDL)
            .map_err(|e| format!("cannot restrict {}: {e}", dir.display()))?;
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

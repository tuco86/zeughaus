//! Starting a shim or a worker as its user, detached from the daemon, so
//! that it outlives a daemon that restarts.
//!
//! - **systemd** (root, `/run/systemd/system` exists): a transient unit in
//!   the user's own manager, `systemd-run --machine=<user>@.host --user`,
//!   with `KillMode=process`. The user's manager runs while the user is
//!   lingering, which `zeughausd install system` turns on. A cgroup per
//!   unit is what lets systemd-oomd take one hungry terminal instead of the
//!   daemon and every shell.
//! - **direct** (root without systemd, or when the user's manager does not
//!   answer): fork, a session of its own, the user's groups, gid and uid,
//!   their home, a clean environment, a second fork, exec.
//! - **service** (the Windows service, as LocalSystem): the user's logon
//!   (`logon`), made at their first start and kept; the process writes its
//!   errors to `zeughausd.log` in the user's state directory, which a
//!   worker's start moves aside beyond 10 MB.
//! - **plain** (a daemon that runs as its user): on unix the same forks
//!   without changing user, with the daemon's environment; on Windows a
//!   detached process.

#[cfg(windows)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};

#[cfg(windows)]
use super::logon::Session;
use super::users::User;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    #[cfg(unix)]
    Systemd,
    #[cfg(unix)]
    Direct,
    Plain,
    #[cfg(windows)]
    Service,
}

impl How {
    /// What this host offers this process.
    pub fn detect(root: bool) -> How {
        #[cfg(unix)]
        return match root {
            true if Path::new("/run/systemd/system").exists() => How::Systemd,
            true => How::Direct,
            false => How::Plain,
        };
        #[cfg(windows)]
        return if root { How::Service } else { How::Plain };
    }
}

/// What a started process is to its user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Worker,
    /// The shim of a terminal.
    Shim(u64),
}

impl Role {
    /// The unit it runs in where units are used.
    #[cfg(unix)]
    pub fn unit(self) -> String {
        match self {
            Role::Worker => "zeughaus-worker".to_owned(),
            Role::Shim(terminal) => format!("zeughaus-shim-{terminal}"),
        }
    }
}

pub struct Spawner {
    exe: PathBuf,
    how: How,
    /// Users whose systemd manager was found unavailable, said once each.
    #[cfg(unix)]
    unmanaged: Mutex<BTreeSet<String>>,
    /// The served users' logons, by name.
    #[cfg(windows)]
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
}

impl Spawner {
    pub fn new(exe: PathBuf, how: How) -> Spawner {
        Spawner {
            exe,
            how,
            #[cfg(unix)]
            unmanaged: Mutex::new(BTreeSet::new()),
            #[cfg(windows)]
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Starts this binary with `args` as `user`, in `role`. Returns once the
    /// process runs; the daemon does not wait for it.
    pub fn spawn_as(&self, user: &User, args: &[OsString], role: Role) -> Result<(), String> {
        match self.how {
            #[cfg(unix)]
            How::Systemd => match self.systemd(user, args, &role.unit()) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let first = self
                        .unmanaged
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(user.name.clone());
                    if first {
                        eprintln!(
                            "[spawn] systemd user manager of {} unavailable: {e}; starting directly",
                            user.name
                        );
                    }
                    self.detached(user, args, true)
                }
            },
            #[cfg(unix)]
            How::Direct => self.detached(user, args, true),
            How::Plain => self.detached(user, args, false),
            #[cfg(windows)]
            How::Service => self.as_service(user, args, role),
        }
    }

    /// The logon of `user`, made at the first call for them and kept.
    #[cfg(windows)]
    pub fn session(&self, user: &User) -> Result<Arc<Session>, String> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = sessions.get(&user.name) {
            return Ok(Arc::clone(session));
        }
        let session = Arc::new(Session::open(user)?);
        sessions.insert(user.name.clone(), Arc::clone(&session));
        Ok(session)
    }

    /// Starts the process through the user's logon, its errors going to the
    /// log in their state directory.
    #[cfg(windows)]
    fn as_service(&self, user: &User, args: &[OsString], role: Role) -> Result<(), String> {
        let session = self.session(user)?;
        let log = session.state_dir.join(super::log::LOG);
        if role == Role::Worker {
            super::log::rotate(&log);
        }
        let stderr = super::log::open(&log)?;
        session.spawn(&self.exe, args, &stderr)
    }

    /// A transient unit of the user's manager: through the machine
    /// interface, else through `runuser` with the user's bus.
    #[cfg(unix)]
    fn systemd(&self, user: &User, args: &[OsString], unit: &str) -> Result<(), String> {
        let tail = |command: &mut Command| {
            command
                .args(["--user", "--collect", "--quiet"])
                .arg(format!("--unit={unit}"))
                .arg("--property=KillMode=process")
                .arg("--")
                .arg(&self.exe)
                .args(args);
        };
        let mut machine = Command::new("systemd-run");
        machine.arg(format!("--machine={}@.host", user.name));
        tail(&mut machine);
        let first = run(machine);
        match &first {
            Ok(()) => return first,
            // The unit runs already: a worker that outlived a restart.
            Err(e) if e.contains("already") => return Ok(()),
            Err(_) => {}
        }
        let runtime = format!("/run/user/{}", user.uid);
        let mut runuser = Command::new("runuser");
        runuser
            .args(["-u", &user.name, "--", "env"])
            .arg(format!("XDG_RUNTIME_DIR={runtime}"))
            .arg(format!("DBUS_SESSION_BUS_ADDRESS=unix:path={runtime}/bus"))
            .arg("systemd-run");
        tail(&mut runuser);
        run(runuser).map_err(|second| format!("{}; {second}", first.unwrap_err()))
    }

    /// Two forks away from the daemon, in a session of its own; as `user`
    /// with a clean environment when `switch`.
    #[cfg(unix)]
    fn detached(&self, user: &User, args: &[OsString], switch: bool) -> Result<(), String> {
        use std::os::unix::process::CommandExt;

        let mut command = Command::new(&self.exe);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let home = std::ffi::CString::new(user.home.as_os_str().as_encoded_bytes())
            .map_err(|_| format!("the home of {} holds a NUL", user.name))?;
        let (uid, gid, groups) = (
            user.uid as libc::uid_t,
            user.gid as libc::gid_t,
            user.groups
                .iter()
                .map(|g| *g as libc::gid_t)
                .collect::<Vec<_>>(),
        );
        let nofile = super::nofile::original();
        if switch {
            command.env_clear();
            command
                .env("HOME", &user.home)
                .env("USER", &user.name)
                .env("LOGNAME", &user.name)
                .env("SHELL", &user.shell)
                .env(
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                );
            let runtime = PathBuf::from(format!("/run/user/{}", user.uid));
            if runtime.is_dir() {
                command.env("XDG_RUNTIME_DIR", runtime);
            }
        }
        // SAFETY: the closure runs in the forked child before exec and calls
        // only async-signal-safe functions (setsid, fork, _exit, setrlimit,
        // setgroups, setgid, setuid, chdir) on values prepared before the
        // fork.
        unsafe {
            command.pre_exec(move || {
                libc::setsid();
                // The limit the daemon raised for itself is not the child's.
                if let Some(limit) = nofile {
                    libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
                // A session leader acquires the first terminal it opens as
                // its controlling one; the grandchild is none, and is never
                // the daemon's child, so a daemon that `exec`s itself cannot
                // leave it a zombie.
                match libc::fork() {
                    -1 => return Err(std::io::Error::last_os_error()),
                    0 => {}
                    _ => libc::_exit(0),
                }
                if switch {
                    #[cfg(target_os = "macos")]
                    let len = groups.len() as libc::c_int;
                    #[cfg(not(target_os = "macos"))]
                    let len = groups.len();
                    if libc::setgroups(len, groups.as_ptr()) != 0
                        || libc::setgid(gid) != 0
                        || libc::setuid(uid) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::chdir(home.as_ptr()) != 0 {
                        // A missing home is no reason not to run.
                        libc::chdir(c"/".as_ptr());
                    }
                }
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.exe.display()))?;
        // The intermediate process exits at once; the program runs on in
        // the grandchild.
        let _ = child.wait();
        Ok(())
    }

    /// A process of the daemon's own user, in a process group of its own.
    #[cfg(windows)]
    fn detached(&self, _user: &User, args: &[OsString], _switch: bool) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        };

        let start = |flags: u32| {
            Command::new(&self.exe)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .creation_flags(flags)
                .spawn()
        };
        let detached = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS;
        // A job that forbids breaking away refuses the flag: the process
        // then stays in the daemon's job.
        start(detached | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| start(detached))
            .map(drop)
            .map_err(|e| format!("cannot start {}: {e}", self.exe.display()))
    }
}

#[cfg(unix)]
fn run(mut command: Command) -> Result<(), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{:?} {}: {}",
            command.get_program(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The arguments a shim starts with.
pub fn shim_args(terminal: u64, socket: &str) -> Vec<OsString> {
    [
        "shim",
        "--terminal",
        &terminal.to_string(),
        "--connect",
        socket,
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

/// The arguments a worker starts with.
pub fn worker_args(socket: &str, state_dir: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["worker", "--connect", socket, "--state-dir"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.push(state_dir.as_os_str().to_owned());
    args
}

//! The daemon's limit of open files. Every terminal keeps exchanges parked
//! at the daemon, about seven descriptors each, so the soft limit a service
//! starts with (256 under launchd) runs out at a few dozen terminals, and
//! then no shim starts and no socket opens. The daemon raises it to the hard
//! limit at start and gives the original back to the shims and workers it
//! starts: a program that uses `select` breaks on a descriptor past 1024.

use std::sync::OnceLock;

/// The limit the daemon started with.
static ORIGINAL: OnceLock<libc::rlimit> = OnceLock::new();

/// The highest soft limit macOS takes below an unlimited hard one.
const OPEN_MAX: libc::rlim_t = 10240;

/// Raises the soft limit to the hard one and says what it became.
pub fn raise() {
    let Some(limit) = get() else {
        eprintln!(
            "[daemon] cannot read the open file limit: {}",
            std::io::Error::last_os_error()
        );
        return;
    };
    let _ = ORIGINAL.set(limit);
    if limit.rlim_cur >= limit.rlim_max {
        return;
    }
    let raised = set(limit.rlim_max, limit.rlim_max)
        || (cfg!(target_os = "macos") && set(limit.rlim_max.min(OPEN_MAX), limit.rlim_max));
    match get() {
        Some(now) if raised => eprintln!(
            "[daemon] open files: soft limit {} (was {})",
            now.rlim_cur, limit.rlim_cur
        ),
        _ => eprintln!(
            "[daemon] cannot raise the soft limit of open files from {}: {}",
            limit.rlim_cur,
            std::io::Error::last_os_error()
        ),
    }
}

/// The limit the daemon started with, for a child to take back; `None`
/// before [`raise`] read it.
pub fn original() -> Option<libc::rlimit> {
    ORIGINAL.get().copied()
}

/// Gives this process its original limit back, before it `exec`s a new
/// daemon that raises it again from there.
pub fn restore() {
    if let Some(limit) = original() {
        set(limit.rlim_cur, limit.rlim_max);
    }
}

fn get() -> Option<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes only into the struct it is given.
    (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0).then_some(limit)
}

fn set(soft: libc::rlim_t, hard: libc::rlim_t) -> bool {
    let limit = libc::rlimit {
        rlim_cur: soft,
        rlim_max: hard,
    };
    // SAFETY: setrlimit only reads the struct it is given.
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 }
}

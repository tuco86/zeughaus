//! Replacing this editor with a fresh start of a build of itself. A restart
//! saves what the window shows, closes the connections cleanly and starts
//! the binary with the same arguments; the new image reads the restore file
//! named by [`crate::app::restore::ENV`]. On unix the start is an `exec`;
//! Windows has none, so the binary starts as a new process and this one
//! ends.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

static EXE: LazyLock<Option<PathBuf>> = LazyLock::new(|| std::env::current_exe().ok());

/// Resolves this executable's path while it still names the running image.
/// After a rebuild replaced the file, `/proc/self/exe` reads "(deleted)";
/// the path taken here is the one that names the new build.
pub fn remember_exe() {
    LazyLock::force(&EXE);
}

/// The executable [`remember_exe`] saw.
pub fn remembered() -> Option<PathBuf> {
    EXE.clone()
}

/// Replaces this process with `exe`, same arguments, with `restore` in its
/// environment. Returns only on failure.
pub fn exec(exe: &Path, restore: &Path) -> std::io::Error {
    let mut command = Command::new(exe);
    command.env(crate::app::restore::ENV, restore);
    replace(command)
}

/// Replaces this process with `exe`, same arguments and environment: a
/// start handed to a newer build. Returns only on failure.
pub fn hand_off(exe: &Path) -> std::io::Error {
    replace(Command::new(exe))
}

fn replace(mut command: Command) -> std::io::Error {
    command.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.exec()
    }
    #[cfg(not(unix))]
    match command.spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => e,
    }
}

/// One item per `SIGUSR1`. Installing the handler is also what keeps the
/// signal's default action -- ending the process -- from applying.
#[cfg(unix)]
pub fn sigusr1() -> impl iced::futures::Stream<Item = ()> {
    use tokio::signal::unix::{Signal, SignalKind, signal};

    iced::futures::stream::unfold(None::<Signal>, |held| async move {
        let mut usr1 = match held {
            Some(usr1) => usr1,
            None => match signal(SignalKind::user_defined1()) {
                Ok(usr1) => usr1,
                Err(e) => {
                    eprintln!("[editor] no restart signal: {e}");
                    return None;
                }
            },
        };
        usr1.recv().await?;
        Some(((), Some(usr1)))
    })
}

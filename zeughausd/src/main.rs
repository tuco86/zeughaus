//! The host's zeughaus binary, in four roles:
//!
//! - `serve`: the daemon, one per host. It owns the host key, the local
//!   socket and the optional listener, the exchanges parked at the CIs, each
//!   user's workspace and activity, and starts shims and workers as their
//!   users (`daemon`).
//! - `shim`: one per terminal, recording its PTY with kraxn (`shim`).
//! - `worker`: one per user. It holds the user's graph document, executes
//!   it -- editors only edit and display, so a node with side effects fires
//!   once instead of once per open window -- and runs jobs, maintenance, the
//!   CI's assignments and agent sessions (`worker`).
//! - the small subcommands: `timeout`, `image-lock`, `install`, `update`,
//!   `version` (`cli`).

mod agents;
mod cli;
mod daemon;
mod enlist;
mod events;
mod feed;
mod graphs;
mod image_lock;
mod install;
mod jobs;
mod local;
mod maintain;
mod parked;
mod proc;
#[cfg(unix)]
mod projects;
mod runner;
mod runs;
mod shim;
mod timeout;
mod transport;
#[cfg(windows)]
mod winjob;
mod worker;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // A terminal's shim is started by the daemon with the terminal it
        // serves and the socket to reach it at; nothing else happens first.
        Some("shim") => shim::main(&args[1..]),
        Some("serve") => daemon::main(&args[1..]),
        _ => cli::run(&args),
    }
}

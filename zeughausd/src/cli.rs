//! The binary's subcommands besides `serve` and `shim`: `worker` serves a
//! user (its flags are checked in `worker`), `timeout` is the deadline a host
//! CI job runs under, `image-lock` the lock a container job's image build
//! holds, and `version`, `update` and `install` are the self-updater's. What
//! a script, an agent or a terminal asks of the CI or of a worker is
//! `zeughaus-cli`'s.
//!
//! ```text
//! zeughausd serve [--state-dir <dir>] [--config <file>] [--service <name>]
//! zeughausd worker [--state-dir <dir>] [--connect <socket>] [--keep-runs <n>]
//! zeughausd timeout <seconds> -- <program> [args..]
//! zeughausd image-lock <file> -- <program> [args..]
//! zeughausd version
//! zeughausd update status|rollback
//! zeughausd install <system|desktop|macos|windows> [--channel <c>] [--bin-dir <dir>] [--from <dir>] [--service <name>] [--no-service]
//! ```

use std::path::Path;
use std::process::ExitCode;

/// What the binary accepts. Nothing serves on arguments it does not know: a
/// second worker on the same state directory would run the first one's
/// graphs.
pub(crate) const USAGE: &str = "\
usage: zeughausd serve [--state-dir <dir>] [--config <file>] [--service <name>]
       zeughausd worker [--state-dir <dir>] [--connect <socket>] [--keep-runs <n>]
       zeughausd timeout <seconds> -- <program> [args..]
       zeughausd image-lock <file> -- <program> [args..]
       zeughausd version
       zeughausd update status|rollback
       zeughausd install <system|desktop|macos|windows> [--channel <c>] [--bin-dir <dir>] [--from <dir>] [--service <name>] [--no-service]";

/// Runs the subcommand `args` name.
///
/// `timeout` and `image-lock` are looked at before `--state-dir` is
/// stripped: everything after their `--` belongs to the program, and a
/// program may have flags of that name.
pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("timeout") => return timeout(&args[1..]),
        Some("image-lock") => return image_lock(&args[1..]),
        _ => {}
    }
    let explicit = match crate::worker::explicit_state_dir(args) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("[zeughausd] {e}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    // The installed daemon follows the release channel and owns the
    // install; a worker keeps its user's own state directory.
    let worker_dir = explicit
        .clone()
        .unwrap_or_else(zeughaus_link::credentials::state_dir);
    let mut positional: Vec<String> = Vec::with_capacity(args.len());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--state-dir" {
            rest.next();
        } else {
            positional.push(arg.clone());
        }
    }
    match positional.first().map(String::as_str) {
        // What the updater runs a new binary with before it trusts it: the
        // answer must not depend on anything but the binary.
        Some("version") if positional.len() == 1 => {
            println!(
                "{} build {}",
                env!("CARGO_PKG_VERSION"),
                zeughaus_update::manifest::own_build()
            );
            ExitCode::SUCCESS
        }
        Some("update") => update(
            &positional[1..],
            &explicit.unwrap_or_else(crate::daemon::installed_state_dir),
        ),
        Some("install") => match crate::install::run(&positional[1..], explicit.as_deref()) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[install] {e}");
                ExitCode::FAILURE
            }
        },
        Some("worker") => {
            let flags = &positional[1..];
            if flags
                .iter()
                .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
            {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            match crate::worker::parse(flags) {
                Ok(parsed) => crate::worker::main(parsed, &worker_dir),
                Err(e) => {
                    eprintln!("[worker] {e}\n{USAGE}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        // Nothing serves without being asked to: a bare invocation says what
        // the binary does.
        None => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
        Some(other) => {
            eprintln!("[zeughausd] unknown subcommand {other:?}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn timeout(args: &[String]) -> ExitCode {
    match crate::timeout::parse(args) {
        Ok(request) => ExitCode::from(crate::timeout::run(&request) as u8),
        Err(e) => {
            eprintln!("[timeout] {e}");
            ExitCode::from(125)
        }
    }
}

fn image_lock(args: &[String]) -> ExitCode {
    match crate::image_lock::parse(args) {
        Ok(request) => ExitCode::from(crate::image_lock::run(&request) as u8),
        Err(e) => {
            eprintln!("[image-lock] {e}");
            ExitCode::from(125)
        }
    }
}

/// `update status|rollback`: what the self-updater installed, and the way
/// back to the build before. It only touches files, so it runs beside a
/// serving daemon, which a rollback asks to be restarted.
fn update(args: &[String], state_dir: &Path) -> ExitCode {
    let answer = std::env::current_exe()
        .map_err(|e| format!("this executable cannot be located: {e}"))
        .and_then(|exe| {
            zeughaus_update::command(args, state_dir, &exe, zeughaus_update::Product::Daemon)
        });
    match answer {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[update] {e}");
            ExitCode::FAILURE
        }
    }
}

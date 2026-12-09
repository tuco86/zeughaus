//! The daemon binary's subcommands: `worker` serves (its flags are checked
//! here), `timeout` is the deadline a host CI job runs under, `image-lock`
//! the lock a container job's image build holds, and `version`, `update` and
//! `install` are the self-updater's. What a script, an agent or a terminal
//! asks of the CI or of a worker is `zeughaus-cli`'s.
//!
//! ```text
//! zeughausd worker [--state-dir <dir>] [--feed-addr <host:port>] [--keep-runs <n>]
//! zeughausd timeout <seconds> -- <program> [args..]
//! zeughausd image-lock <file> -- <program> [args..]
//! zeughausd version
//! zeughausd update status|rollback
//! zeughausd install <desktop|macos|service|windows> [--channel <c>] [--feed-addr <a>] [--bin-dir <dir>] [--from <dir>] [--no-service]
//! ```

use std::path::Path;
use std::process::ExitCode;

/// What the binary accepts. A worker serves on whatever state directory it
/// is given, so an argument it does not know must never fall through to
/// serving: a second worker on the same state directory takes the first
/// one's terminals.
pub(crate) const USAGE: &str = "\
usage: zeughausd worker [--state-dir <dir>] [--feed-addr <host:port>] [--keep-runs <n>]
       zeughausd timeout <seconds> -- <program> [args..]
       zeughausd image-lock <file> -- <program> [args..]
       zeughausd version
       zeughausd update status|rollback
       zeughausd install <desktop|macos|service|windows> [--channel <c>] [--feed-addr <a>] [--bin-dir <dir>] [--from <dir>] [--no-service]";

/// Runs `timeout` if the first argument names it. Checked before the serving
/// flags are read and before `--state-dir` is stripped: everything after the
/// `--` belongs to the program, and a program may have flags of that name.
pub fn timeout(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("timeout") {
        return None;
    }
    let code = match crate::timeout::parse(&args[1..]) {
        Ok(request) => ExitCode::from(crate::timeout::run(&request) as u8),
        Err(e) => {
            eprintln!("[timeout] {e}");
            ExitCode::from(125)
        }
    };
    Some(code)
}

/// Runs `image-lock` if the first argument names it. Checked early, like
/// `timeout`: everything after the `--` belongs to the program.
pub fn image_lock(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("image-lock") {
        return None;
    }
    let code = match crate::image_lock::parse(&args[1..]) {
        Ok(request) => ExitCode::from(crate::image_lock::run(&request) as u8),
        Err(e) => {
            eprintln!("[image-lock] {e}");
            ExitCode::from(125)
        }
    };
    Some(code)
}

/// Runs a subcommand if the first argument names one. `None` means the
/// arguments are the worker's own and the process should serve.
///
/// `--state-dir <path>` is the one flag both modes share; it is already
/// resolved into `state_dir` and is removed here so it can stand anywhere.
pub fn run(args: &[String], state_dir: &Path) -> Option<ExitCode> {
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
            Some(ExitCode::SUCCESS)
        }
        Some("update") => Some(update(&positional[1..], state_dir)),
        Some("install") => Some(match crate::install::run(&positional[1..], state_dir) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[install] {e}");
                ExitCode::FAILURE
            }
        }),
        Some("worker") => match check_serve_args(&positional[1..]) {
            Ok(ServeArgs::Serve) => None,
            Ok(ServeArgs::Help) => {
                println!("{USAGE}");
                Some(ExitCode::SUCCESS)
            }
            Err(e) => {
                eprintln!("[worker] {e}\n{USAGE}");
                Some(ExitCode::FAILURE)
            }
        },
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Some(ExitCode::SUCCESS)
        }
        // Nothing serves without being asked to: a bare invocation says what
        // the binary does.
        None => {
            eprintln!("{USAGE}");
            Some(ExitCode::FAILURE)
        }
        Some(other) => {
            eprintln!("[zeughausd] unknown subcommand {other:?}\n{USAGE}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// `update status|rollback`: what the self-updater installed, and the way
/// back to the build before. It only touches files, so it runs beside a
/// serving runner, which a rollback asks to be restarted.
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

#[derive(Debug, PartialEq, Eq)]
enum ServeArgs {
    Serve,
    Help,
}

/// Whether `args` (without `--state-dir`) are the serving mode's own. The
/// values are parsed where they are used; this only refuses what no mode
/// reads.
fn check_serve_args(args: &[String]) -> Result<ServeArgs, String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(ServeArgs::Help),
            "--feed-addr" | "--keep-runs" => {
                if rest.next().is_none() {
                    return Err(format!("{arg} needs a value"));
                }
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(ServeArgs::Serve)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_serving_flags_serve() {
        // The shapes the installed units start the worker with.
        for serve in [
            &[][..],
            &["--feed-addr", "10.8.0.10:7443"][..],
            &["--keep-runs", "20"][..],
        ] {
            assert_eq!(check_serve_args(&args(serve)), Ok(ServeArgs::Serve));
        }
        assert_eq!(check_serve_args(&args(&["--help"])), Ok(ServeArgs::Help));
        assert_eq!(
            check_serve_args(&args(&["--keep-runs", "3", "-h"])),
            Ok(ServeArgs::Help)
        );
        assert!(check_serve_args(&args(&["--version"])).is_err());
        assert!(check_serve_args(&args(&["status"])).is_err());
        assert!(check_serve_args(&args(&["--keep-runs"])).is_err());
    }
}

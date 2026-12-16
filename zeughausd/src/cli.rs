//! The binary's command line. `serve` is the daemon, `install`, `update`
//! and `version` are the self-updater's; `worker` and `shim` are what the
//! daemon starts, hidden from the help. `timeout` and `image-lock` are read
//! before the parser: everything after their `--` belongs to the program,
//! and their exit codes follow coreutils `timeout`, which job scripts rely
//! on. What a person or an agent asks of the CI or of a worker is `zh`'s.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::builder::PossibleValue;
use clap::{CommandFactory, Parser, Subcommand};

/// The zeughaus host daemon and its updater.
#[derive(Debug, Parser)]
#[command(
    name = "zeughausd",
    after_help = "Job scripts also run `zeughausd timeout <SECONDS> -- <PROGRAM> [ARGS..]` \
                  and `zeughausd image-lock <FILE> -- <PROGRAM> [ARGS..]`."
)]
pub(crate) struct Cli {
    /// The state directory, instead of the one the command defaults to.
    #[arg(long, global = true, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Serves as this host's daemon until it is stopped.
    Serve {
        /// The configuration, instead of `zeughausd.toml` in the state
        /// directory.
        #[arg(long, value_name = "F")]
        config: Option<PathBuf>,
        /// Runs as the Windows service of this name.
        #[arg(long, value_name = "NAME")]
        service: Option<String>,
        /// Serves the user it runs as alone, on `<state-dir>/sock`, also as
        /// root: the only user of a container, a test's daemon.
        #[arg(long, conflicts_with = "service")]
        user_mode: bool,
    },
    /// Installs the unpacked release on this host as one of the ways the daemon runs.
    Install(crate::install::Request),
    /// Shows what the self-updater installed, or goes back to the build before.
    Update {
        #[arg(value_parser = [
            PossibleValue::new("status").help("The channel followed and the builds installed"),
            PossibleValue::new("rollback").help("Puts the build before back in place"),
        ])]
        action: String,
    },
    /// Prints this binary's version and build.
    Version,
    /// Serves as the worker of the state directory's user until it is stopped.
    #[command(hide = true)]
    Worker(crate::worker::Args),
    /// Records one terminal's PTY for the daemon.
    #[command(hide = true)]
    Shim {
        /// The terminal this shim serves.
        #[arg(long, value_name = "N")]
        terminal: u64,
        /// The daemon's local socket.
        #[arg(long, value_name = "SOCKET")]
        connect: String,
    },
}

/// Runs what the command line asks for.
pub fn run() -> ExitCode {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(OsStr::to_str)
    {
        Some("timeout") => return timeout(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("image-lock") => return image_lock(&std::env::args().skip(2).collect::<Vec<_>>()),
        _ => {}
    }
    let Cli { state_dir, command } = Cli::parse();
    match command {
        Command::Serve {
            config,
            service,
            user_mode,
        } => {
            if cfg!(not(windows)) && service.is_some() {
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        "--service runs the Windows service",
                    )
                    .exit();
            }
            crate::daemon::main(state_dir, config, service, user_mode)
        }
        Command::Shim { terminal, connect } => crate::shim::main(terminal, connect),
        // The installed daemon follows the release channel and owns the
        // install; a worker keeps its user's own state directory.
        Command::Worker(args) => crate::worker::main(
            args,
            &state_dir.unwrap_or_else(zeughaus_link::credentials::state_dir),
        ),
        // What the updater runs a new binary with before it trusts it: the
        // answer must not depend on anything but the binary.
        Command::Version => {
            println!(
                "{} build {}",
                env!("CARGO_PKG_VERSION"),
                zeughaus_update::manifest::own_build()
            );
            ExitCode::SUCCESS
        }
        Command::Update { action } => update(
            action,
            &state_dir.unwrap_or_else(crate::daemon::installed_state_dir),
        ),
        Command::Install(request) => match crate::install::run(&request, state_dir.as_deref()) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[install] {e}");
                ExitCode::FAILURE
            }
        },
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
fn update(action: String, state_dir: &Path) -> ExitCode {
    let answer = std::env::current_exe()
        .map_err(|e| format!("this executable cannot be located: {e}"))
        .and_then(|exe| {
            zeughaus_update::command(&[action], state_dir, &exe, zeughaus_update::Product::Daemon)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(argv: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("zeughausd").chain(argv.iter().copied()))
    }

    #[test]
    fn the_command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn serve_takes_its_config_and_service_and_the_state_dir_anywhere() {
        let cli = parse(&["serve", "--config", "/c.toml", "--state-dir", "/s"]).unwrap();
        assert_eq!(cli.state_dir.as_deref(), Some(Path::new("/s")));
        let Command::Serve {
            config,
            service,
            user_mode,
        } = cli.command
        else {
            panic!("{:?}", cli.command)
        };
        assert_eq!(config.as_deref(), Some(Path::new("/c.toml")));
        assert_eq!(service, None);
        assert!(!user_mode);
        assert!(matches!(
            parse(&["serve", "--user-mode"]).unwrap().command,
            Command::Serve {
                user_mode: true,
                ..
            }
        ));
        assert!(parse(&["serve", "--user-mode", "--service", "zeughausd"]).is_err());
        let cli = parse(&["--state-dir", "/s", "serve", "--service", "zeughausd-try"]).unwrap();
        assert_eq!(cli.state_dir.as_deref(), Some(Path::new("/s")));
        assert!(matches!(
            cli.command,
            Command::Serve { service: Some(name), .. } if name == "zeughausd-try"
        ));
        assert!(parse(&["serve", "--config"]).is_err());
        assert!(parse(&["serve", "extra"]).is_err());
    }

    #[test]
    fn install_names_a_profile() {
        let cli = parse(&["install", "desktop", "--no-service"]).unwrap();
        assert!(matches!(cli.command, Command::Install(_)));
        assert!(parse(&["install"]).is_err());
    }

    #[test]
    fn update_is_status_or_rollback() {
        for action in ["status", "rollback"] {
            let cli = parse(&["update", action]).unwrap();
            assert!(matches!(cli.command, Command::Update { action: a } if a == action));
        }
        assert!(parse(&["update", "now"]).is_err());
        assert!(parse(&["update"]).is_err());
    }

    #[test]
    fn version_takes_nothing() {
        assert!(matches!(
            parse(&["version"]).unwrap().command,
            Command::Version
        ));
        assert!(parse(&["version", "x"]).is_err());
    }

    #[test]
    fn nothing_runs_without_a_command() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["frobnicate"]).is_err());
    }

    /// The flags `daemon::spawn::worker_args` starts a worker with.
    #[test]
    fn the_flags_the_daemon_starts_a_worker_with_parse() {
        let cli = parse(&[
            "worker",
            "--connect",
            "weida+unix://%2Fs/",
            "--state-dir",
            "/home/u/.local/state/zeughaus",
            "--keep-runs",
            "20",
        ])
        .unwrap();
        assert_eq!(
            cli.state_dir.as_deref(),
            Some(Path::new("/home/u/.local/state/zeughaus"))
        );
        let Command::Worker(args) = cli.command else {
            panic!("{:?}", cli.command)
        };
        assert_eq!(
            args,
            crate::worker::Args {
                connect: Some("weida+unix://%2Fs/".to_owned()),
                keep_runs: 20
            }
        );
        let Command::Worker(args) = parse(&["worker"]).unwrap().command else {
            panic!("no worker")
        };
        assert_eq!(args.connect, None);
        assert_eq!(args.keep_runs, crate::jobs::DEFAULT_KEEP_RUNS);
        assert!(parse(&["worker", "--feed-addr", "10.0.0.1:7443"]).is_err());
        assert!(parse(&["worker", "--keep-runs"]).is_err());
        assert!(parse(&["worker", "--keep-runs", "x"]).is_err());
    }

    /// The flags `daemon::spawn::shim_args` starts a shim with.
    #[test]
    fn the_arguments_name_a_terminal_and_a_daemon() {
        let cli = parse(&["shim", "--terminal", "7", "--connect", "weida+unix://%2Fs/"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Shim { terminal: 7, connect } if connect == "weida+unix://%2Fs/"
        ));
        assert!(parse(&["shim", "--terminal", "x", "--connect", "a"]).is_err());
        assert!(parse(&["shim", "--terminal", "7"]).is_err());
        assert!(parse(&["shim", "--wal", "f"]).is_err());
    }

    #[test]
    fn the_help_hides_what_the_daemon_starts() {
        let help = Cli::command().render_long_help().to_string();
        for visible in ["serve", "install", "update", "version"] {
            assert!(help.contains(visible), "{help}");
        }
        assert!(!help.contains("worker"), "{help}");
        assert!(!help.contains("shim"), "{help}");
    }
}

//! `zh`, the zeughaus command line: what a person, a script or an agent asks
//! of a host and of the CI, beside the daemon that serves.
//!
//! Every command is a noun and a verb ([`cli`]); `zh --help` and `zh <noun>
//! --help` say what each prints and exits with ([`exit`]). None of them
//! serves or takes a lock, so each runs beside the daemon and the worker of
//! the same state directory.
//!
//! A host is reached as an editor reaches it ([`hosts`]): its own socket on
//! this machine, else a direct dial, else through a CI. The CI is reached
//! as [`ci`] says.

mod agents;
mod ci;
mod claude;
mod cli;
mod exit;
mod hosts;
mod maintain;
mod release;
mod secret;
#[cfg(test)]
mod sim;
mod term;
#[cfg(unix)]
mod tidy;
#[cfg(windows)]
mod winjob;
mod worker;

use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use serde_json::json;
use zeughaus_link::credentials;

use crate::cli::{
    CheckoutCommand, Cli, Command, HostCommand, MaintenanceCommand, NodeCommand, OnOff,
    SessionCommand, WorkerCommand,
};
use crate::exit::{Answer, Failure};

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.version {
        return version().print(false);
    }
    let Some(command) = cli.command else {
        // `arg_required_else_help` answers a bare `zh`; global options alone
        // still name no command.
        let _ = Cli::command().print_help();
        return exit::Exit::Usage.into();
    };
    let json = cli.json;
    let state_dir = cli.state_dir.unwrap_or_else(credentials::state_dir);
    let state_dir = state_dir.as_path();
    let ci_url = cli.ci;
    let answered = match command {
        Command::Host {
            command: HostCommand::List,
        } => hosts::list(state_dir),
        Command::Term { command } => term::run(state_dir, ci_url, command),
        Command::Node {
            command: NodeCommand::Trigger { node, payload, on },
        } => worker::trigger(state_dir, &on, node, payload),
        Command::Worker {
            command: WorkerCommand::Hold { state, on },
        } => worker::hold(state_dir, &on, state == OnOff::On),
        Command::Maintenance {
            command: MaintenanceCommand::List,
        } => maintain::list(state_dir),
        Command::Checkout { command } => checkout(state_dir, ci_url, command, json),
        Command::Ci { command } => ci::run(ci_url, state_dir, |_, toolbox| async move {
            ci::ci(&toolbox, command).await
        }),
        Command::Repo { command } => ci::run(ci_url, state_dir, |_, toolbox| async move {
            ci::repo(&toolbox, command).await
        }),
        Command::Pipeline { command } => ci::run(ci_url, state_dir, |client, toolbox| async move {
            ci::pipeline(&client, &toolbox, command).await
        }),
        Command::Job { command } => ci::run(ci_url, state_dir, |_, toolbox| async move {
            ci::job(&toolbox, command).await
        }),
        Command::State { command } => ci::run(ci_url, state_dir, |_, toolbox| async move {
            ci::state(&toolbox, command).await
        }),
        Command::Ticket { command } => ci::run(ci_url, state_dir, |client, toolbox| async move {
            ci::ticket(&client, &toolbox, command).await
        }),
        Command::Session { command } => {
            return session(state_dir, ci_url, command, json);
        }
        Command::Claim { command } => ci::run(ci_url, state_dir, |client, toolbox| async move {
            ci::claim(&client, &toolbox, command).await
        }),
        Command::Ask { command } => ci::run(ci_url, state_dir, |client, _| async move {
            ci::ask(&client, command).await
        }),
        Command::Claude { command } => claude::run(ci_url, state_dir, command, json),
        Command::Secret { command } => return secret::run(command, json),
        Command::Release { command } => command.run().map_err(Failure::from),
        Command::Version => Ok(version()),
    };
    match answered {
        Ok(answer) => answer.print(json),
        Err(failure) => exit::report(&failure),
    }
}

/// `zh session ...`: `show` and `open` ask the CI; `plan`, `master` and
/// `work` run in the terminal they were started in, until the session
/// ends, and print no answer of their own.
fn session(
    state_dir: &std::path::Path,
    ci_url: Option<String>,
    command: SessionCommand,
    json: bool,
) -> ExitCode {
    let in_terminal = match &command {
        SessionCommand::Plan { .. } => Some("plan"),
        SessionCommand::Master { .. } => Some("master"),
        SessionCommand::Work { .. } => Some("work"),
        SessionCommand::Show { .. } | SessionCommand::Open { .. } => None,
    };
    if json && let Some(word) = in_terminal {
        return exit::report(&Failure::usage(format!(
            "--json is not available for session {word}"
        )));
    }
    let answered = match command {
        SessionCommand::Show { id } => ci::run(ci_url, state_dir, |client, _| async move {
            ci::session_show(&client, id).await
        }),
        SessionCommand::Open { runner, repo } => {
            ci::run(ci_url, state_dir, |client, toolbox| async move {
                ci::session_open(&client, &toolbox, runner, repo).await
            })
        }
        SessionCommand::Plan {
            repo,
            branch,
            origin,
            ticket,
            resume,
        } => {
            return agents::plan(state_dir, &repo, &branch, &origin, ticket, resume)
                .unwrap_or_else(|failure| exit::report(&failure));
        }
        SessionCommand::Master {
            repo,
            ticket,
            branch,
            origin,
        } => {
            return agents::master(state_dir, &repo, ticket, &branch, &origin)
                .unwrap_or_else(|failure| exit::report(&failure));
        }
        SessionCommand::Work { origin, branch } => {
            return exit::report(&agents::work(&origin, &branch));
        }
    };
    match answered {
        Ok(answer) => answer.print(json),
        Err(failure) => exit::report(&failure),
    }
}

/// `zh checkout ...`: the checkouts of the CI's repositories on this host.
#[cfg(unix)]
fn checkout(
    state_dir: &std::path::Path,
    ci_url: Option<String>,
    command: CheckoutCommand,
    json: bool,
) -> Result<Answer, Failure> {
    match command {
        CheckoutCommand::Tidy { dry_run } => tidy::tidy(state_dir, ci_url, dry_run, json),
        CheckoutCommand::List => tidy::list(state_dir, ci_url),
    }
}

#[cfg(not(unix))]
fn checkout(
    _state_dir: &std::path::Path,
    _ci_url: Option<String>,
    _command: CheckoutCommand,
    _json: bool,
) -> Result<Answer, Failure> {
    Err(Failure::failed(
        "zh checkout is not supported on this platform",
    ))
}

/// What the build jobs ask a stamped binary: the answer must not depend on
/// anything but the binary.
fn version() -> Answer {
    let build = zeughaus_update::manifest::own_build();
    let version = env!("CARGO_PKG_VERSION");
    Answer::new(
        format!("{version} build {build}"),
        json!({ "version": version, "build": build }),
    )
}

/// Seconds since the unix epoch.
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

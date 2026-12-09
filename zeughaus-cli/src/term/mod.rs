//! `term`: the terminals of a user on a host, for a script or a test that
//! has no editor. Each is a kraxn session `"<n>"` of that host, served by
//! its shim at `/kraxn/view` of `Service::Session(n)`; the list and new
//! terminals are the daemon's (`/activity` and `/workspace` of
//! `Service::Daemon`). The host and user are named as in [`crate::hosts`].
//!
//! ```text
//! zeughaus-cli term list [--host H] [--user U]
//! zeughaus-cli term dump [--host H] [--user U] <n> [--rows N]
//! zeughaus-cli term dump --ci <session> [--rows N]
//! zeughaus-cli term send [--host H] [--user U] <n> <text>
//! zeughaus-cli term spawn [--host H] [--user U]
//! ```
//!
//! - `list` prints one line per terminal, `<n> <kind> <state> <label>`: the
//!   live ones, then the newest closed ones.
//! - `dump` joins as a viewer and prints the last N history rows (none
//!   without `--rows`), then the screen, as plain text. With `--ci` it
//!   joins a log the CI archived instead, at the CI's `/kraxn/view`, by its
//!   session there: `session-<id>` of an agent session, the run of a job.
//! - `send` joins with control, takes it if another viewer holds it, pastes
//!   the text and presses Enter, and leaves once the session wrote
//!   something or after 2 s. Leaving hands control back.
//! - `spawn` opens a tab with a shell of the default profile and prints the
//!   new terminal's id.

mod control;
mod text;

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use kraxn::{Input, Key, KeyEvent, Modifiers, Target};
use kraxn_weida::{Access, Down, Up, VIEW_PATH, View};
use zeughaus_link::ACTIVITY_PATH;
use zeughaus_link::activity::{ActivityEntry, ActivityKind, ActivityState, ActivityUpdate};
use zeughaus_link::daemon::WORKSPACE_PATH;
use zeughaus_link::route::Service;
use zeughaus_route::Duplex;

use crate::hosts::{Args, Hosts, Reached, Selector, run};
use crate::mcp::client::{Client, Link};

/// How long a step of a session may take: the restore, a page of rows, the
/// lease.
const STEP_WAIT: Duration = Duration::from_secs(10);

/// How long `send` waits for the session to answer what it typed.
const ECHO_WAIT: Duration = Duration::from_secs(2);

/// How long `spawn` waits for the daemon to make the terminal.
const SPAWN_WAIT: Duration = Duration::from_secs(15);

/// What `term` was asked.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    List,
    Dump {
        terminal: u64,
        rows: u64,
    },
    /// A log the CI archived, by its session at the CI.
    Archived {
        session: String,
        rows: u64,
    },
    Send {
        terminal: u64,
        text: String,
    },
    Spawn,
}

const USAGE: &str = "term takes list, dump <n> [--rows N], send <n> <text> or spawn, \
                     each with [--host H] [--user U], or dump --ci <session> [--rows N]";

fn terminal_id(text: &str) -> Result<u64, String> {
    text.parse::<u64>()
        .map_err(|_| format!("{text:?} is no terminal number"))
}

fn parse(args: &[String]) -> Result<(Selector, Command), String> {
    let Some((subcommand, rest)) = args.split_first() else {
        return Err(USAGE.to_owned());
    };
    let extra: &[&'static str] = if subcommand == "dump" {
        &["--rows", "--ci"]
    } else {
        &[]
    };
    let parsed = Args::parse(rest, extra)?;
    let rows = match parsed.flag("--rows") {
        None => 0,
        Some(rows) => rows
            .parse::<u64>()
            .map_err(|_| format!("--rows {rows:?} is no number"))?,
    };
    let command = match (subcommand.as_str(), parsed.operands.as_slice()) {
        ("list", []) => Command::List,
        ("list", _) => return Err("term list takes no operands".to_owned()),
        ("dump", []) if parsed.flag("--ci").is_some() => {
            if parsed.on != Selector::default() {
                return Err("term dump --ci reads the CI, on no host and as no user".to_owned());
            }
            Command::Archived {
                session: parsed.flag("--ci").unwrap_or_default().to_owned(),
                rows,
            }
        }
        ("dump", [terminal]) if parsed.flag("--ci").is_none() => Command::Dump {
            terminal: terminal_id(terminal)?,
            rows,
        },
        ("dump", _) => {
            return Err("term dump takes one terminal number, or --ci and a session".to_owned());
        }
        ("send", [terminal, text]) => Command::Send {
            terminal: terminal_id(terminal)?,
            text: text.clone(),
        },
        ("send", _) => return Err("term send takes a terminal number and one text".to_owned()),
        ("spawn", []) => Command::Spawn,
        ("spawn", _) => return Err("term spawn takes no operands".to_owned()),
        (other, _) => return Err(format!("unknown term subcommand {other:?}: {USAGE}")),
    };
    Ok((parsed.on, command))
}

/// `term ...`.
pub fn run_term(args: &[String], state_dir: &Path) -> ExitCode {
    let (on, command) = match parse(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("[term] {e}\n{}", crate::USAGE);
            return ExitCode::FAILURE;
        }
    };
    run("term", async move {
        if let Command::Archived { session, rows } = command {
            return archived(state_dir, &session, rows).await;
        }
        let (hosts, reached) = Hosts::reach(state_dir, &on).await?;
        let answer = match command {
            Command::List => list(&hosts, &reached).await,
            Command::Dump { terminal, rows } => dump(&hosts, &reached, terminal, rows).await,
            Command::Send { terminal, text } => send(&hosts, &reached, terminal, text).await,
            Command::Spawn => spawn(&hosts, &reached).await,
            Command::Archived { .. } => unreachable!("read from the CI above"),
        };
        hosts.shutdown().await;
        answer
    })
}

fn kind_name(kind: ActivityKind) -> &'static str {
    match kind {
        ActivityKind::Shell => "shell",
        ActivityKind::Session => "session",
        ActivityKind::Job => "job",
        ActivityKind::Trigger => "trigger",
        ActivityKind::CiJob => "ci_job",
        ActivityKind::Maintenance => "maintenance",
    }
}

fn state_name(state: ActivityState) -> &'static str {
    match state {
        ActivityState::Running => "running",
        ActivityState::Exited => "exited",
        ActivityState::Closed => "closed",
    }
}

/// What `term list` prints: `<n> <kind> <state> <label>` per terminal, a
/// label's line breaks turned into spaces so a terminal stays one line.
fn activity_text(entries: &[ActivityEntry]) -> String {
    let mut text = String::new();
    for entry in entries {
        let label = entry.label.replace(['\n', '\r'], " ");
        text.push_str(&format!(
            "{} {} {} {label}\n",
            entry.terminal,
            kind_name(entry.kind),
            state_name(entry.state)
        ));
    }
    text
}

async fn list(hosts: &Hosts, reached: &Reached) -> Result<String, String> {
    let Duplex { to, mut from } = hosts.open(reached, Service::Daemon, ACTIVITY_PATH).await?;
    let first = tokio::time::timeout(STEP_WAIT, zeughaus_link::activity::read_update(&mut from))
        .await
        .map_err(|_| "activity: no list within 10 s".to_owned())?;
    // The exchange is followed for as long as its request half is open; the
    // list is all this command wants.
    drop(to);
    match first {
        Ok(Some(ActivityUpdate::Full(entries))) => Ok(activity_text(&entries)),
        Ok(Some(ActivityUpdate::Entry(_))) => {
            Err("activity: the daemon sent a change before the list".to_owned())
        }
        Ok(None) => Err("activity: the daemon ended the exchange".to_owned()),
        Err(e) => Err(format!("activity: {e}")),
    }
}

/// The next frame of `view` within `wait`.
async fn next(view: &mut View, wait: Duration, what: &str) -> Result<Down, String> {
    match tokio::time::timeout(wait, view.next()).await {
        Ok(Some(Down::Refused(refusal))) => Err(format!("the session refused: {refusal:?}")),
        Ok(Some(Down::Lagged)) => Err("the session dropped this viewer".to_owned()),
        Ok(Some(down)) => Ok(down),
        Ok(None) => Err(format!("the session ended the stream before {what}")),
        Err(_) => Err(format!("no {what} within {} s", wait.as_secs())),
    }
}

/// Joins terminal `n` with `access`; the view and its restore's screen
/// bytes, size and history rows. Not a participant whose size counts: this
/// command must not resize the terminal.
async fn join(
    hosts: &Hosts,
    reached: &Reached,
    terminal: u64,
    access: Access,
) -> Result<(View, Down), String> {
    let dial = hosts
        .dial(reached, Service::Session(terminal), VIEW_PATH)
        .await?;
    let view = View::join(
        hosts.runtime(),
        &dial,
        &terminal.to_string(),
        Target::BASIC,
        0,
        None,
        access,
    )
    .await
    .map_err(|e| format!("terminal {terminal}: {e}"))?;
    restored(view).await
}

/// `view` and the restore it begins with.
async fn restored(mut view: View) -> Result<(View, Down), String> {
    loop {
        match next(&mut view, STEP_WAIT, "restore").await? {
            restore @ Down::Restore { .. } => return Ok((view, restore)),
            _ => continue,
        }
    }
}

async fn dump(
    hosts: &Hosts,
    reached: &Reached,
    terminal: u64,
    wanted: u64,
) -> Result<String, String> {
    let (view, restore) = join(hosts, reached, terminal, Access::View).await?;
    text_of(view, restore, wanted).await
}

/// `term dump --ci <session>`: the CI's own viewer of one of its logs, as an
/// editor joins it, on the CI `zeughaus.toml` names first.
async fn archived(state_dir: &Path, session: &str, wanted: u64) -> Result<String, String> {
    let client = Client::new(Link::resolve(None, state_dir));
    let answer = async {
        let (runtime, requester) = client.stream(VIEW_PATH).await?;
        let view = View::join(
            &runtime,
            requester.as_ref(),
            session,
            Target::BASIC,
            0,
            None,
            Access::View,
        )
        .await
        .map_err(|e| format!("{session}: {e}"))?;
        let (view, restore) = restored(view).await?;
        text_of(view, restore, wanted).await
    }
    .await;
    client.shutdown().await;
    answer
}

/// The last `wanted` history rows of a joined session, then its screen, as
/// plain text.
async fn text_of(mut view: View, restore: Down, wanted: u64) -> Result<String, String> {
    let Down::Restore {
        bytes, dims, rows, ..
    } = restore
    else {
        unreachable!("a joined view begins with its restore");
    };
    let mut lines = Vec::new();
    let mut start = rows.end.saturating_sub(wanted).max(rows.start);
    let mut id = 0;
    while start < rows.end {
        let end = (start + text::PAGE).min(rows.end);
        id += 1;
        if !view.send(Up::Rows {
            id,
            range: start..end,
        }) {
            return Err("the session ended the stream".to_owned());
        }
        let page = loop {
            match next(&mut view, STEP_WAIT, "history rows").await? {
                Down::Rows { id: got, bytes, .. } if got == id => break bytes,
                _ => continue,
            }
        };
        lines.extend(text::rows(&page));
        start = end;
    }
    lines.extend(text::screen(&bytes, dims));
    let mut out = String::new();
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// What `send` types: the text as a paste, then Enter.
fn typed(text: String) -> [Input; 2] {
    [
        Input::Paste(text),
        Input::Key(KeyEvent::new(Key::Enter, Modifiers::NONE)),
    ]
}

async fn send(
    hosts: &Hosts,
    reached: &Reached,
    terminal: u64,
    text: String,
) -> Result<String, String> {
    let (mut view, _) = join(hosts, reached, terminal, Access::Control).await?;
    // The first viewer with control access holds the lease from its join
    // and is told so right after the restore; anyone later takes it.
    let mut controls = matches!(view.try_next(), Some(Down::Control(true)));
    if !controls && !view.send(Up::TakeControl) {
        return Err("the session ended the stream".to_owned());
    }
    while !controls {
        if let Down::Control(c) = next(&mut view, STEP_WAIT, "control").await? {
            controls = c;
        }
    }
    for input in typed(text) {
        if !view.send(Up::Input(input)) {
            return Err("the session ended the stream".to_owned());
        }
    }
    // Output after the input is what the program made of it; and the input
    // is surely written once the session answered.
    let echoed = async {
        loop {
            match view.next().await {
                Some(Down::Live { bytes, .. }) if !bytes.is_empty() => return,
                Some(_) => {}
                None => return,
            }
        }
    };
    let _ = tokio::time::timeout(ECHO_WAIT, echoed).await;
    Ok(format!("sent to terminal {terminal}\n"))
}

async fn spawn(hosts: &Hosts, reached: &Reached) -> Result<String, String> {
    let Duplex { mut to, mut from } = hosts.open(reached, Service::Daemon, WORKSPACE_PATH).await?;
    let made = async {
        let attached = control::attach(&mut to, &mut from).await?;
        let command = control::new_tab();
        let request = command.request;
        control::send(&mut to, command).await?;
        let after = control::applied(&mut from, request).await?;
        control::new_terminal(&attached.workspace, &after)
            .ok_or_else(|| "the workspace shows no new terminal".to_owned())
    };
    let terminal = tokio::time::timeout(SPAWN_WAIT, made)
        .await
        .map_err(|_| {
            format!(
                "workspace: no new terminal within {} s",
                SPAWN_WAIT.as_secs()
            )
        })?
        .map_err(|e| format!("workspace: {e}"))?;
    Ok(format!("{}\n", terminal.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn term_commands_parse() {
        assert_eq!(
            parse(&args(&["list", "--host", "home-b"])).unwrap(),
            (
                Selector {
                    host: Some("home-b".into()),
                    user: None,
                },
                Command::List
            )
        );
        assert_eq!(
            parse(&args(&["dump", "3", "--rows", "40"])).unwrap().1,
            Command::Dump {
                terminal: 3,
                rows: 40
            }
        );
        assert_eq!(
            parse(&args(&["dump", "3"])).unwrap().1,
            Command::Dump {
                terminal: 3,
                rows: 0
            }
        );
        assert_eq!(
            parse(&args(&["send", "--user", "zeughaus", "3", "ls -la"])).unwrap(),
            (
                Selector {
                    host: None,
                    user: Some("zeughaus".into()),
                },
                Command::Send {
                    terminal: 3,
                    text: "ls -la".into()
                }
            )
        );
        assert_eq!(parse(&args(&["spawn"])).unwrap().1, Command::Spawn);
        assert_eq!(
            parse(&args(&["dump", "--ci", "session-3", "--rows", "40"]))
                .unwrap()
                .1,
            Command::Archived {
                session: "session-3".into(),
                rows: 40
            }
        );
        for bad in [
            &[][..],
            &["list", "x"][..],
            &["dump"][..],
            &["dump", "x"][..],
            &["dump", "3", "--rows", "many"][..],
            &["dump", "3", "--ci", "session-3"][..],
            &["dump", "--ci", "session-3", "--host", "home-b"][..],
            &["send", "3"][..],
            &["send", "3", "a", "b"][..],
            &["send", "3", "--rows", "1"][..],
            &["spawn", "1"][..],
            &["kill", "1"][..],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_terminal_is_one_line() {
        let entry = |terminal, kind, state, label: &str| ActivityEntry {
            terminal,
            run: None,
            kind,
            label: label.into(),
            state,
            started: 1,
            ended: None,
            code: None,
            killed: false,
            agent: None,
        };
        assert_eq!(
            activity_text(&[
                entry(3, ActivityKind::Shell, ActivityState::Running, "bash"),
                entry(
                    1,
                    ActivityKind::CiJob,
                    ActivityState::Closed,
                    "sim hello\n#4"
                ),
            ]),
            "3 shell running bash\n1 ci_job closed sim hello #4\n"
        );
        assert_eq!(activity_text(&[]), "");
    }
}

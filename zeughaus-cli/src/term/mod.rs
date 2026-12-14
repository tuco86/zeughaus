//! `zh term`: the terminals of a user on a host, for a script or a test that
//! has no editor. Each is a kraxn session `"<n>"` of that host, served by its
//! shim at `/kraxn/view` of `Service::Session(n)`; the list and new terminals
//! are the daemon's (`/activity` and `/workspace` of `Service::Daemon`). The
//! host and user are named as in [`crate::hosts`].
//!
//! - `list` prints one line per terminal, `<n> <kind> <state> <label>`: the
//!   live ones, then the newest closed ones.
//! - `read` joins as a viewer and prints the last N history rows (none
//!   without `--rows`), then the screen, as plain text. With `--archived` it
//!   joins a log the CI archived instead, at the CI's `/kraxn/view`, by its
//!   session there: `session-<id>` of an agent session, the run of a job.
//! - `send` joins with control, takes it if another viewer holds it, pastes
//!   the text and presses Enter, and leaves once the session wrote
//!   something or after 2 s. Leaving hands control back.
//! - `open` opens a tab with a shell of the default profile and prints the
//!   new terminal's id.

mod control;
mod text;

use std::path::Path;
use std::time::Duration;

use kraxn::{Input, Key, KeyEvent, Modifiers, Target};
use kraxn_weida::{Access, Down, Up, VIEW_PATH, View};
use serde_json::json;
use zeughaus_link::ACTIVITY_PATH;
use zeughaus_link::activity::{ActivityEntry, ActivityKind, ActivityState, ActivityUpdate};
use zeughaus_link::daemon::WORKSPACE_PATH;
use zeughaus_link::route::Service;
use zeughaus_route::Duplex;

use crate::ci::client::{Client, Link};
use crate::cli::{HostArgs, TermCommand};
use crate::exit::{Answer, Failure};
use crate::hosts::{Hosts, Reached, block_on};

/// How long a step of a session may take: the restore, a page of rows, the
/// lease.
const STEP_WAIT: Duration = Duration::from_secs(10);

/// How long `send` waits for the session to answer what it typed.
const ECHO_WAIT: Duration = Duration::from_secs(2);

/// How long `open` waits for the daemon to make the terminal.
const SPAWN_WAIT: Duration = Duration::from_secs(15);

/// `zh term ...`.
pub fn run(
    state_dir: &Path,
    ci_url: Option<String>,
    command: TermCommand,
) -> Result<Answer, Failure> {
    block_on(async move {
        if let TermCommand::Read {
            archived: Some(session),
            rows,
            ..
        } = &command
        {
            let text = archived(state_dir, ci_url, session, *rows).await?;
            return Ok(Answer::new(text.clone(), json!({ "text": text })));
        }
        let on: HostArgs = match &command {
            TermCommand::List { on }
            | TermCommand::Read { on, .. }
            | TermCommand::Send { on, .. }
            | TermCommand::Open { on } => on.clone(),
        };
        let (hosts, reached) = Hosts::reach(state_dir, &on).await?;
        let answer = on_host(&hosts, &reached, command).await;
        hosts.shutdown().await;
        answer
    })
}

/// A `term` command on the reached host.
async fn on_host(
    hosts: &Hosts,
    reached: &Reached,
    command: TermCommand,
) -> Result<Answer, Failure> {
    match command {
        TermCommand::List { .. } => {
            let entries = list(hosts, reached).await?;
            Ok(Answer::new(activity_text(&entries), json!(entries)))
        }
        TermCommand::Read { terminal, rows, .. } => {
            let terminal =
                terminal.ok_or_else(|| Failure::usage("name a terminal or --archived"))?;
            let text = read(hosts, reached, terminal, rows).await?;
            Ok(Answer::new(text.clone(), json!({ "text": text })))
        }
        TermCommand::Send { terminal, text, .. } => {
            send(hosts, reached, terminal, text).await?;
            Ok(Answer::new(
                format!("sent to terminal {terminal}"),
                json!({ "terminal": terminal }),
            ))
        }
        TermCommand::Open { .. } => {
            let terminal = open(hosts, reached).await?;
            Ok(Answer::new(
                terminal.to_string(),
                json!({ "terminal": terminal }),
            ))
        }
    }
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

async fn list(hosts: &Hosts, reached: &Reached) -> Result<Vec<ActivityEntry>, Failure> {
    let Duplex { to, mut from } = hosts.open(reached, Service::Daemon, ACTIVITY_PATH).await?;
    let first = tokio::time::timeout(STEP_WAIT, zeughaus_link::activity::read_update(&mut from))
        .await
        .map_err(|_| Failure::no_answer("activity: no list within 10 s"))?;
    // The exchange is followed for as long as its request half is open; the
    // list is all this command wants.
    drop(to);
    match first {
        Ok(Some(ActivityUpdate::Full(entries))) => Ok(entries),
        Ok(Some(ActivityUpdate::Entry(_))) => Err(Failure::failed(
            "activity: the daemon sent a change before the list",
        )),
        Ok(None) => Err(Failure::no_answer(
            "activity: the daemon ended the exchange",
        )),
        Err(e) => Err(Failure::no_answer(format!("activity: {e}"))),
    }
}

/// The next frame of `view` within `wait`.
async fn next(view: &mut View, wait: Duration, what: &str) -> Result<Down, Failure> {
    match tokio::time::timeout(wait, view.next()).await {
        Ok(Some(Down::Refused(refusal))) => Err(Failure::no_answer(format!(
            "the session refused: {refusal:?}"
        ))),
        Ok(Some(Down::Lagged)) => Err(Failure::failed("the session dropped this viewer")),
        Ok(Some(down)) => Ok(down),
        Ok(None) => Err(Failure::no_answer(format!(
            "the session ended the stream before {what}"
        ))),
        Err(_) => Err(Failure::no_answer(format!(
            "no {what} within {} s",
            wait.as_secs()
        ))),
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
) -> Result<(View, Down), Failure> {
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
    .map_err(|e| Failure::no_answer(format!("terminal {terminal}: {e}")))?;
    restored(view).await
}

/// `view` and the restore it begins with.
async fn restored(mut view: View) -> Result<(View, Down), Failure> {
    loop {
        match next(&mut view, STEP_WAIT, "restore").await? {
            restore @ Down::Restore { .. } => return Ok((view, restore)),
            _ => continue,
        }
    }
}

async fn read(
    hosts: &Hosts,
    reached: &Reached,
    terminal: u64,
    wanted: u64,
) -> Result<String, Failure> {
    let (view, restore) = join(hosts, reached, terminal, Access::View).await?;
    text_of(view, restore, wanted).await
}

/// `term read --archived <session>`: the CI's own viewer of one of its
/// logs, as an editor joins it.
async fn archived(
    state_dir: &Path,
    ci_url: Option<String>,
    session: &str,
    wanted: u64,
) -> Result<String, Failure> {
    let client = Client::new(Link::resolve(ci_url, state_dir));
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
        .map_err(|e| Failure::no_answer(format!("{session}: {e}")))?;
        let (view, restore) = restored(view).await?;
        text_of(view, restore, wanted).await
    }
    .await;
    client.shutdown().await;
    answer
}

/// The last `wanted` history rows of a joined session, then its screen, as
/// plain text.
async fn text_of(mut view: View, restore: Down, wanted: u64) -> Result<String, Failure> {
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
            return Err(Failure::no_answer("the session ended the stream"));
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
) -> Result<(), Failure> {
    let ended = || Failure::no_answer("the session ended the stream");
    let (mut view, _) = join(hosts, reached, terminal, Access::Control).await?;
    // The first viewer with control access holds the lease from its join
    // and is told so right after the restore; anyone later takes it.
    let mut controls = matches!(view.try_next(), Some(Down::Control(true)));
    if !controls && !view.send(Up::TakeControl) {
        return Err(ended());
    }
    while !controls {
        if let Down::Control(c) = next(&mut view, STEP_WAIT, "control").await? {
            controls = c;
        }
    }
    for input in typed(text) {
        if !view.send(Up::Input(input)) {
            return Err(ended());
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
    Ok(())
}

/// Opens a tab with a shell; the new terminal's id.
async fn open(hosts: &Hosts, reached: &Reached) -> Result<u64, Failure> {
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
            Failure::no_answer(format!(
                "workspace: no new terminal within {} s",
                SPAWN_WAIT.as_secs()
            ))
        })?
        .map_err(|e| Failure::failed(format!("workspace: {e}")))?;
    Ok(terminal.0)
}

#[cfg(test)]
mod tests {
    use super::*;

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

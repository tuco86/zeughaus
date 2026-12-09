//! The daemon's workspace control exchange (`/workspace` of
//! `Service::Daemon`) as far as `term spawn` speaks it: frames of the mux
//! control codec (`FrameHeader` and `Message` of `zeughaus-mux`), an attach,
//! one command, its reply and the snapshot that shows what it did.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeughaus_mux::workspace::ProfileId;
use zeughaus_mux::{
    ClientHello, ClientInstanceId, Command, CommandOutcome, ControlAttach, ControlAttached,
    FrameHeader, MAJOR, MINOR, Message, RequestId, TerminalId, TopologyCommand, WorkspaceSnapshot,
};

/// The daemon's service of a user's workspace.
pub const WORKSPACE_PATH: &str = "/workspace";

/// Reads one frame; `Ok(None)` when the stream finished between frames.
///
/// The header is decoded, and its length bounded by the kind, before a body
/// byte is read, so the peer cannot make this process allocate more than the
/// kind allows.
pub async fn read_frame(from: &mut (impl AsyncRead + Unpin)) -> Result<Option<Message>, String> {
    let mut header = [0u8; FrameHeader::LEN];
    match from.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let header = FrameHeader::decode(&header).map_err(|e| e.to_string())?;
    let mut body = vec![0u8; header.length as usize];
    from.read_exact(&mut body)
        .await
        .map_err(|e| e.to_string())?;
    Message::decode(header.kind, &body)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Writes one frame, encoded whole first so it is written completely or not
/// at all.
pub async fn write_frame(
    to: &mut (impl AsyncWrite + Unpin),
    message: &Message,
    request_id: u64,
) -> Result<(), String> {
    let bytes = message
        .encode(request_id)
        .map_err(|e| format!("encode {:?}: {e}", message.kind()))?;
    to.write_all(&bytes)
        .await
        .map_err(|e| format!("write {:?}: {e}", message.kind()))
}

/// The id this process attaches with: it names one client to the daemon,
/// and authorizes nothing.
fn client_instance() -> ClientInstanceId {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        // No OS entropy is no reason to fail: the id only has to differ
        // from other clients', which the process's hash keys do.
        use std::hash::{BuildHasher, Hasher, RandomState};
        bytes[..8].copy_from_slice(&RandomState::new().build_hasher().finish().to_le_bytes());
        bytes[8..].copy_from_slice(&RandomState::new().build_hasher().finish().to_le_bytes());
    }
    ClientInstanceId::from_bytes(bytes)
}

/// Attaches and reads the answer.
pub async fn attach(
    to: &mut (impl AsyncWrite + Unpin),
    from: &mut (impl AsyncRead + Unpin),
) -> Result<ControlAttached, String> {
    let hello = ClientHello {
        major: MAJOR,
        minor: MINOR,
        client: client_instance(),
        capabilities: Vec::new(),
        known_incarnation: None,
        known_revision: None,
    };
    write_frame(to, &Message::ControlAttach(ControlAttach { hello }), 0).await?;
    match read_frame(from).await? {
        Some(Message::ControlAttached(attached)) => Ok(attached),
        Some(Message::Error(error)) => Err(format!("attach refused: {}", error.message)),
        Some(other) => Err(format!("attach answered with {:?}", other.kind())),
        None => Err("the daemon ended the exchange before it attached".to_owned()),
    }
}

/// The command `term spawn` sends: a new tab with a shell of the default
/// profile.
pub fn new_tab() -> Command {
    Command {
        request: RequestId(1),
        command: TopologyCommand::NewTerminalTab {
            profile: ProfileId::DEFAULT,
        },
    }
}

/// Reads until the reply to `request` and a snapshot at least as new as the
/// revision it applied: that snapshot.
pub async fn applied(
    from: &mut (impl AsyncRead + Unpin),
    request: RequestId,
) -> Result<WorkspaceSnapshot, String> {
    let mut latest: Option<WorkspaceSnapshot> = None;
    let mut revision: Option<u64> = None;
    loop {
        if let (Some(snapshot), Some(revision)) = (&latest, revision)
            && snapshot.revision >= revision
        {
            return Ok(latest.take().expect("checked"));
        }
        match read_frame(from).await? {
            Some(Message::WorkspaceSnapshot(snapshot)) => latest = Some(snapshot),
            Some(Message::CommandReply(reply)) if reply.request == request => match reply.outcome {
                CommandOutcome::Applied { revision: r } => revision = Some(r),
                CommandOutcome::Refused { reason } => return Err(format!("refused: {reason}")),
            },
            Some(Message::Error(error)) => return Err(error.message),
            // Another request's reply, or a kind the daemon should not send
            // here: neither says anything about this command.
            Some(_) => {}
            None => return Err("the daemon ended the exchange before it answered".to_owned()),
        }
    }
}

/// Every terminal a snapshot names: in panes and detached.
fn terminals(snapshot: &WorkspaceSnapshot) -> BTreeSet<TerminalId> {
    snapshot
        .terminals()
        .chain(snapshot.detached.iter().map(|d| d.terminal))
        .collect()
}

/// The terminal `after` names and `before` did not: the newest when another
/// client made one at the same time, because ids come from a counter.
pub fn new_terminal(before: &WorkspaceSnapshot, after: &WorkspaceSnapshot) -> Option<TerminalId> {
    let known = terminals(before);
    terminals(after)
        .into_iter()
        .filter(|id| !known.contains(id))
        .max()
}

#[cfg(test)]
mod tests {
    use zeughaus_mux::{
        DetachedTerminal, PaneId, PaneNode, RunnerIncarnation, SurfaceRef, TabId, TabSnapshot,
        WorkspaceItem,
    };

    use super::*;

    fn tab(id: u64, terminal: u64) -> WorkspaceItem {
        WorkspaceItem::Tab(TabSnapshot {
            id: TabId(id),
            title: format!("tab {id}"),
            accent_rgba: None,
            root: PaneNode::Leaf {
                pane_id: PaneId(id),
                surface: SurfaceRef::Terminal(TerminalId(terminal)),
            },
        })
    }

    fn snapshot(revision: u64, items: Vec<WorkspaceItem>, detached: &[u64]) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            incarnation: RunnerIncarnation::from_bytes([1; 16]),
            revision,
            items,
            detached: detached
                .iter()
                .map(|&t| DetachedTerminal {
                    terminal: TerminalId(t),
                    title: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn the_new_terminal_is_the_one_not_there_before() {
        let before = snapshot(3, vec![tab(1, 4)], &[7]);
        let after = snapshot(4, vec![tab(1, 4), tab(2, 9)], &[7]);
        assert_eq!(new_terminal(&before, &after), Some(TerminalId(9)));
        // A detached terminal attached to a pane is no new one.
        let attached = snapshot(5, vec![tab(1, 4), tab(3, 7)], &[]);
        assert_eq!(new_terminal(&before, &attached), None);
        let two = snapshot(6, vec![tab(1, 4), tab(2, 9), tab(3, 10)], &[7]);
        assert_eq!(new_terminal(&before, &two), Some(TerminalId(10)));
    }
}

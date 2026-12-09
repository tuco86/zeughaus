//! The messages of the control exchange.
//!
//! One control exchange per client, long-lived, on the daemon's `/workspace`.
//! It opens with [`ControlAttach`] and is answered with [`ControlAttached`]:
//! hello and the whole topology in one message, so the first paint needs one
//! round trip. Then [`Command`]s go up and [`CommandReply`]s and fresh
//! [`WorkspaceSnapshot`]s come down.
//!
//! A server that gets anything but an attach first answers with
//! [`WireError`] and ends the exchange.

use serde::{Deserialize, Serialize};

use crate::id::{ClientInstanceId, RequestId, RunnerIncarnation};
use crate::workspace::{TopologyCommand, WorkspaceSnapshot};

/// A capability either side may offer. Unknown ones are ignored; known
/// ones are used only when both sides list them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Capability(pub u16);

impl Capability {
    /// Reserved for zstd on large snapshots. Neither side offers it; the
    /// frame flag and the id are held so adding it is a minor version, not a
    /// redesign.
    pub const COMPRESSION: Capability = Capability(1);
}

/// What a client says first on the control exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub major: u8,
    pub minor: u8,
    pub client: ClientInstanceId,
    pub capabilities: Vec<Capability>,
    /// What the client still holds from a previous attach, so the daemon can
    /// tell it whether any of it survived. Purely advisory: the daemon
    /// always answers with the authoritative snapshot.
    pub known_incarnation: Option<RunnerIncarnation>,
    pub known_revision: Option<u64>,
}

/// What the daemon answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHello {
    pub major: u8,
    /// The lower of the two minors: what both sides speak.
    pub minor: u8,
    pub incarnation: RunnerIncarnation,
    pub capabilities: Vec<Capability>,
    /// The user whose workspace this exchange edits: the one the daemon
    /// maps the client's key or local uid to.
    pub principal: String,
    /// The profiles a terminal may be created from, by id and label.
    pub profiles: Vec<(u32, String)>,
}

/// Opens the control exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlAttach {
    pub hello: ClientHello,
}

/// Answers it: everything needed for a first paint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttached {
    pub hello: ServerHello,
    pub workspace: WorkspaceSnapshot,
}

/// A topology command with its correlation id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub request: RequestId,
    pub command: TopologyCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandOutcome {
    /// Applied; the snapshot at `revision` follows or preceded this reply.
    Applied { revision: u64 },
    /// Not applied, and why, in words for the status bar.
    Refused { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandReply {
    pub request: RequestId,
    pub outcome: CommandOutcome,
}

/// Why an exchange is being ended by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    /// Protocol major mismatch.
    Version,
    /// The peer is not allowed to do this.
    Unauthorized,
    /// The first frame was not an attach, or a frame was malformed.
    Protocol,
    /// A bound was exceeded.
    Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    pub code: ErrorCode,
    pub message: String,
}

/// Every message that can be a frame body, with its numeric kind in
/// [`crate::Kind`].
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    ControlAttach(ControlAttach),
    ControlAttached(ControlAttached),
    Command(Command),
    CommandReply(CommandReply),
    WorkspaceSnapshot(WorkspaceSnapshot),
    Error(WireError),
}

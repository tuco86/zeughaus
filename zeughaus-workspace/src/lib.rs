//! A host's workspace on the wire: the tabs, groups and pane trees of one
//! user there, and the control exchange that edits them.
//!
//! The daemon owns each user's workspace and serves it on `/workspace`;
//! editors and `zeughaus-cli` attach to it as clients. A pane names what it
//! shows -- a terminal by [`TerminalId`], a graph, a CI view -- and nothing
//! of the terminal itself travels here: a terminal is a kraxn session of its
//! own.
//!
//! Pure types and a bounded codec, so the wasm editor shares them. The
//! optional `tokio` feature adds [`stream`], which reads and writes frames
//! on an async stream.
//!
//! The wire is a sequence of frames on one exchange. Every frame is a fixed
//! [`FrameHeader`] (length, protocol version, numeric message kind, flags,
//! request id) followed by a `postcard` body whose size the header declares
//! and the kind bounds ([`Kind::max_body`]) -- a declared length over the
//! bound is refused before anything is allocated. Enum ordering is never
//! the discriminant on the wire: kinds are explicit numbers, and adding a
//! variant to [`Message`] means assigning it a number in [`Kind`].
//!
//! [`FrameHeader`]: codec::FrameHeader
//! [`Kind::max_body`]: codec::Kind::max_body
//! [`Message`]: message::Message

pub mod codec;
pub mod id;
pub mod message;
#[cfg(feature = "tokio")]
pub mod stream;
pub mod workspace;

pub use codec::{CodecError, FrameHeader, Kind, MAJOR, MINOR};
pub use id::{
    ClientInstanceId, GroupId, PaneId, RequestId, RunnerIncarnation, SplitId, TabId, TerminalId,
    WorkspaceId,
};
pub use message::{
    Capability, ClientHello, Command, CommandOutcome, CommandReply, ControlAttach, ControlAttached,
    ErrorCode, Message, ServerHello, WireError,
};
pub use workspace::{
    AttachTarget, Axis, DetachedTerminal, GroupSnapshot, PROJECT_COLORS, PaneNode, PaneTarget,
    ProfileId, Side, SurfaceRef, TabSlot, TabSnapshot, TopologyCommand, WorkspaceItem,
    WorkspaceSnapshot, project_color,
};

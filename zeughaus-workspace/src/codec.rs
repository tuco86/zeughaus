//! Frames: a fixed header, a bounded `postcard` body.
//!
//! ```text
//! 0      2     3     4      6      7        8         12                 20
//! +------+-----+-----+------+------+--------+---------+------------------+
//! | 'Z''M'| maj | min | kind | flags| reserv | length  | request id       |
//! +------+-----+-----+------+------+--------+---------+------------------+
//! ```
//!
//! All integers little-endian. `length` is the body's byte count and is
//! checked against the kind's bound before the body is read, so a hostile
//! peer cannot make either side allocate more than [`MAX_BODY`] bytes.
//! `request id` is meaningful for [`Kind::Command`] / [`Kind::CommandReply`];
//! elsewhere it is zero.
//!
//! The body is `postcard`, which is compact, self-delimiting only through
//! `length`, and not self-describing: every enum here is decoded by its
//! declared variant order, which is why the variant order of every type in
//! this crate is part of the protocol and a new variant goes last.
//! [`Message::decode`] validates every bound the body declares before the
//! message is handed on -- a tree too deep, a ratio out of range, a title too
//! long -- so a decoded message is a valid one.

use std::fmt;

use serde::de::DeserializeOwned;

use crate::message::Message;
use crate::workspace::{
    MAX_TITLE_BYTES, MAX_TREE_DEPTH, MIN_RATIO, PaneNode, TopologyCommand, WorkspaceSnapshot,
};

/// Protocol version. A major mismatch refuses the attach; a minor is the
/// lower of the two sides'. The minor keeps counting across majors.
pub const MAJOR: u8 = 6;
pub const MINOR: u8 = 3;

const MAGIC: [u8; 2] = *b"ZM";

/// Bounds of the kinds' bodies.
const SMALL: u32 = 64 * 1024;
const MEDIUM: u32 = 1024 * 1024;

/// The largest body of any kind: an attach answer, a snapshot and its hello.
pub const MAX_BODY: u32 = MEDIUM + SMALL;

/// Reserved: the body is zstd-compressed. Refused by both sides until the
/// capability is offered.
pub const FLAG_COMPRESSED: u8 = 1;

/// Most tabs in a snapshot (grouped ones included), and most leaves in a
/// tree.
pub const MAX_TABS: usize = 256;
pub const MAX_LEAVES: usize = 256;
/// Most groups in a snapshot.
pub const MAX_GROUPS: usize = 64;
/// Most owned terminals a snapshot may list as detached.
pub const MAX_DETACHED: usize = 256;

/// The numeric kind of a frame. Numbers are the wire; names may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum Kind {
    ControlAttach = 0x01,
    ControlAttached = 0x02,
    Command = 0x03,
    CommandReply = 0x04,
    WorkspaceSnapshot = 0x05,
    Error = 0x7f,
}

impl Kind {
    pub fn from_u16(value: u16) -> Option<Kind> {
        Some(match value {
            0x01 => Kind::ControlAttach,
            0x02 => Kind::ControlAttached,
            0x03 => Kind::Command,
            0x04 => Kind::CommandReply,
            0x05 => Kind::WorkspaceSnapshot,
            0x7f => Kind::Error,
            _ => return None,
        })
    }

    /// The largest body this kind may declare.
    pub fn max_body(self) -> u32 {
        match self {
            Kind::ControlAttach | Kind::Command | Kind::CommandReply | Kind::Error => SMALL,
            Kind::WorkspaceSnapshot => MEDIUM,
            Kind::ControlAttached => MAX_BODY,
        }
    }
}

/// The fixed frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub major: u8,
    pub minor: u8,
    pub kind: Kind,
    pub flags: u8,
    pub length: u32,
    pub request_id: u64,
}

impl FrameHeader {
    pub const LEN: usize = 20;

    pub fn new(kind: Kind, length: u32, request_id: u64) -> FrameHeader {
        FrameHeader {
            major: MAJOR,
            minor: MINOR,
            kind,
            flags: 0,
            length,
            request_id,
        }
    }

    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = self.major;
        out[3] = self.minor;
        out[4..6].copy_from_slice(&(self.kind as u16).to_le_bytes());
        out[6] = self.flags;
        out[7] = 0;
        out[8..12].copy_from_slice(&self.length.to_le_bytes());
        out[12..20].copy_from_slice(&self.request_id.to_le_bytes());
        out
    }

    /// Parses and bounds a header. A header that passes is one whose body
    /// may be read: known kind, supported major, no unknown flag, and a
    /// length within the kind's bound.
    pub fn decode(bytes: &[u8; Self::LEN]) -> Result<FrameHeader, CodecError> {
        if bytes[0..2] != MAGIC {
            return Err(CodecError::Magic);
        }
        let major = bytes[2];
        if major != MAJOR {
            return Err(CodecError::Major(major));
        }
        let minor = bytes[3];
        let raw_kind = u16::from_le_bytes([bytes[4], bytes[5]]);
        let kind = Kind::from_u16(raw_kind).ok_or(CodecError::UnknownKind(raw_kind))?;
        let flags = bytes[6];
        if flags != 0 {
            return Err(CodecError::Flags(flags));
        }
        let length = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if length > kind.max_body() {
            return Err(CodecError::TooLong {
                kind,
                length,
                max: kind.max_body(),
            });
        }
        let request_id = u64::from_le_bytes(bytes[12..20].try_into().expect("8 bytes"));
        Ok(FrameHeader {
            major,
            minor,
            kind,
            flags,
            length,
            request_id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    Magic,
    Major(u8),
    UnknownKind(u16),
    Flags(u8),
    TooLong {
        kind: Kind,
        length: u32,
        max: u32,
    },
    /// The body did not decode as the kind's type.
    Body(String),
    /// The body decoded but breaks a bound.
    Invalid(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::Magic => f.write_str("not a workspace frame"),
            CodecError::Major(m) => write!(f, "protocol major {m}, this side speaks {MAJOR}"),
            CodecError::UnknownKind(k) => write!(f, "unknown frame kind {k:#x}"),
            CodecError::Flags(b) => write!(f, "unsupported frame flags {b:#x}"),
            CodecError::TooLong { kind, length, max } => {
                write!(f, "{kind:?} body of {length} bytes exceeds {max}")
            }
            CodecError::Body(e) => write!(f, "malformed body: {e}"),
            CodecError::Invalid(what) => write!(f, "invalid body: {what}"),
        }
    }
}

impl std::error::Error for CodecError {}

impl Message {
    pub fn kind(&self) -> Kind {
        match self {
            Message::ControlAttach(_) => Kind::ControlAttach,
            Message::ControlAttached(_) => Kind::ControlAttached,
            Message::Command(_) => Kind::Command,
            Message::CommandReply(_) => Kind::CommandReply,
            Message::WorkspaceSnapshot(_) => Kind::WorkspaceSnapshot,
            Message::Error(_) => Kind::Error,
        }
    }

    /// The body alone. Validated first: a message this side would refuse to
    /// receive is refused here, where the bug is.
    pub fn encode_body(&self) -> Result<Vec<u8>, CodecError> {
        self.validate()?;
        let body = match self {
            Message::ControlAttach(m) => postcard::to_stdvec(m),
            Message::ControlAttached(m) => postcard::to_stdvec(m),
            Message::Command(m) => postcard::to_stdvec(m),
            Message::CommandReply(m) => postcard::to_stdvec(m),
            Message::WorkspaceSnapshot(m) => postcard::to_stdvec(m),
            Message::Error(m) => postcard::to_stdvec(m),
        }
        .map_err(|e| CodecError::Body(e.to_string()))?;
        let max = self.kind().max_body();
        if body.len() > max as usize {
            return Err(CodecError::TooLong {
                kind: self.kind(),
                length: body.len() as u32,
                max,
            });
        }
        Ok(body)
    }

    /// Header plus body, ready to write.
    pub fn encode(&self, request_id: u64) -> Result<Vec<u8>, CodecError> {
        let body = self.encode_body()?;
        let header = FrameHeader::new(self.kind(), body.len() as u32, request_id);
        let mut out = Vec::with_capacity(FrameHeader::LEN + body.len());
        out.extend_from_slice(&header.encode());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes and validates a body of `kind`.
    pub fn decode(kind: Kind, body: &[u8]) -> Result<Message, CodecError> {
        let message = match kind {
            Kind::ControlAttach => Message::ControlAttach(from(body)?),
            Kind::ControlAttached => Message::ControlAttached(from(body)?),
            Kind::Command => Message::Command(from(body)?),
            Kind::CommandReply => Message::CommandReply(from(body)?),
            Kind::WorkspaceSnapshot => Message::WorkspaceSnapshot(from(body)?),
            Kind::Error => Message::Error(from(body)?),
        };
        message.validate()?;
        Ok(message)
    }

    /// Every bound a body declares, checked. A message that passes can be
    /// handed to code that indexes by its numbers.
    pub fn validate(&self) -> Result<(), CodecError> {
        match self {
            Message::ControlAttach(m) => {
                if m.hello.capabilities.len() > 64 {
                    return Err(CodecError::Invalid("too many capabilities"));
                }
            }
            Message::ControlAttached(m) => {
                if m.hello.capabilities.len() > 64 {
                    return Err(CodecError::Invalid("too many capabilities"));
                }
                if m.hello.principal.len() > MAX_TITLE_BYTES {
                    return Err(CodecError::Invalid("principal too long"));
                }
                if m.hello.profiles.len() > 64
                    || m.hello
                        .profiles
                        .iter()
                        .any(|(_, l)| l.len() > MAX_TITLE_BYTES)
                {
                    return Err(CodecError::Invalid("profiles"));
                }
                validate_workspace(&m.workspace)?;
            }
            Message::Command(m) => validate_command(&m.command)?,
            Message::CommandReply(m) => {
                if let crate::message::CommandOutcome::Refused { reason } = &m.outcome
                    && reason.len() > MAX_TITLE_BYTES
                {
                    return Err(CodecError::Invalid("reason too long"));
                }
            }
            Message::WorkspaceSnapshot(m) => validate_workspace(m)?,
            Message::Error(m) => {
                if m.message.len() > MAX_TITLE_BYTES {
                    return Err(CodecError::Invalid("error message too long"));
                }
            }
        }
        Ok(())
    }
}

fn from<T: DeserializeOwned>(body: &[u8]) -> Result<T, CodecError> {
    postcard::from_bytes(body).map_err(|e| CodecError::Body(e.to_string()))
}

fn validate_workspace(w: &WorkspaceSnapshot) -> Result<(), CodecError> {
    if w.tabs().count() > MAX_TABS {
        return Err(CodecError::Invalid("too many tabs"));
    }
    if w.groups().count() > MAX_GROUPS {
        return Err(CodecError::Invalid("too many groups"));
    }
    if w.groups().any(|g| {
        g.name.len() > MAX_TITLE_BYTES
            || g.project
                .as_ref()
                .is_some_and(|p| p.len() > MAX_TITLE_BYTES)
    }) {
        return Err(CodecError::Invalid("group name too long"));
    }
    let mut leaves = 0;
    for tab in w.tabs() {
        if tab.title.len() > MAX_TITLE_BYTES {
            return Err(CodecError::Invalid("tab title too long"));
        }
        validate_tree(&tab.root, &mut leaves)?;
    }
    if leaves > MAX_LEAVES {
        return Err(CodecError::Invalid("too many panes"));
    }
    if w.detached.len() > MAX_DETACHED {
        return Err(CodecError::Invalid("too many detached terminals"));
    }
    for detached in &w.detached {
        if detached.title.len() > MAX_TITLE_BYTES {
            return Err(CodecError::Invalid("detached title too long"));
        }
    }
    Ok(())
}

fn validate_tree(node: &PaneNode, leaves: &mut usize) -> Result<(), CodecError> {
    if node.depth() > MAX_TREE_DEPTH {
        return Err(CodecError::Invalid("pane tree too deep"));
    }
    *leaves += node.leaf_count();
    validate_ratios(node)
}

fn validate_ratios(node: &PaneNode) -> Result<(), CodecError> {
    match node {
        PaneNode::Leaf { .. } => Ok(()),
        PaneNode::Split {
            ratio,
            first,
            second,
            ..
        } => {
            if !ratio.is_finite() || *ratio < MIN_RATIO || *ratio > 1.0 - MIN_RATIO {
                return Err(CodecError::Invalid("split ratio out of range"));
            }
            validate_ratios(first)?;
            validate_ratios(second)
        }
    }
}

fn validate_command(c: &TopologyCommand) -> Result<(), CodecError> {
    match c {
        TopologyCommand::ResizeSplit { ratio, .. }
            if !ratio.is_finite() || *ratio < MIN_RATIO || *ratio > 1.0 - MIN_RATIO =>
        {
            Err(CodecError::Invalid("split ratio out of range"))
        }
        TopologyCommand::RenameTab { title: Some(t), .. }
        | TopologyCommand::NewGroup { name: t, .. }
        | TopologyCommand::RenameGroup { name: t, .. }
            if t.len() > MAX_TITLE_BYTES =>
        {
            Err(CodecError::Invalid("title too long"))
        }
        TopologyCommand::OpenProject { origin, branch }
            if origin.len() > MAX_TITLE_BYTES || branch.len() > MAX_TITLE_BYTES =>
        {
            Err(CodecError::Invalid("project name too long"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::*;
    use crate::message::*;
    use crate::workspace::*;

    /// The header bytes are the protocol. If this changes, so has the wire,
    /// and MAJOR goes with it.
    #[test]
    fn header_golden_bytes() {
        let header = FrameHeader::new(Kind::WorkspaceSnapshot, 0x0002_0304, 0x1122_3344_5566_7788);
        let bytes = header.encode();
        assert_eq!(
            bytes,
            [
                b'Z', b'M', 6, 3, 0x05, 0x00, 0, 0, 0x04, 0x03, 0x02, 0x00, 0x88, 0x77, 0x66, 0x55,
                0x44, 0x33, 0x22, 0x11
            ]
        );
        assert_eq!(FrameHeader::decode(&bytes), Ok(header));
    }

    /// Kind numbers are the wire, not the enum order.
    #[test]
    fn kind_numbers_are_stable() {
        let expected = [
            (Kind::ControlAttach, 0x01),
            (Kind::ControlAttached, 0x02),
            (Kind::Command, 0x03),
            (Kind::CommandReply, 0x04),
            (Kind::WorkspaceSnapshot, 0x05),
            (Kind::Error, 0x7f),
        ];
        for (kind, number) in expected {
            assert_eq!(kind as u16, number);
            assert_eq!(Kind::from_u16(number), Some(kind));
        }
        assert_eq!(Kind::from_u16(0x06), None);
        assert_eq!(Kind::from_u16(0x10), None);
    }

    #[test]
    fn a_header_is_refused_before_its_body_is_read() {
        let mut bad = FrameHeader::new(Kind::Command, 0, 0).encode();
        bad[0] = b'X';
        assert_eq!(FrameHeader::decode(&bad), Err(CodecError::Magic));

        let mut major = FrameHeader::new(Kind::Command, 0, 0).encode();
        major[2] = MAJOR + 1;
        assert_eq!(
            FrameHeader::decode(&major),
            Err(CodecError::Major(MAJOR + 1))
        );

        let mut kind = FrameHeader::new(Kind::Command, 0, 0).encode();
        kind[4] = 0x77;
        assert_eq!(
            FrameHeader::decode(&kind),
            Err(CodecError::UnknownKind(0x77))
        );

        let mut flags = FrameHeader::new(Kind::Command, 0, 0).encode();
        flags[6] = FLAG_COMPRESSED;
        assert_eq!(FrameHeader::decode(&flags), Err(CodecError::Flags(1)));

        let long = FrameHeader::new(Kind::Command, Kind::Command.max_body() + 1, 0).encode();
        assert!(matches!(
            FrameHeader::decode(&long),
            Err(CodecError::TooLong { .. })
        ));
    }

    fn workspace() -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            incarnation: RunnerIncarnation::from_bytes([1; 16]),
            revision: 4,
            items: vec![
                WorkspaceItem::Tab(TabSnapshot {
                    id: TabId(1),
                    title: "main".into(),
                    accent_rgba: Some([1, 2, 3, 255]),
                    root: PaneNode::Split {
                        id: SplitId(1),
                        axis: Axis::Horizontal,
                        ratio: 0.4,
                        first: Box::new(PaneNode::Leaf {
                            pane_id: PaneId(1),
                            surface: SurfaceRef::Graph(77),
                        }),
                        second: Box::new(PaneNode::Leaf {
                            pane_id: PaneId(2),
                            surface: SurfaceRef::Terminal(TerminalId(3)),
                        }),
                    },
                }),
                WorkspaceItem::Group(GroupSnapshot {
                    id: GroupId(5),
                    name: "Triggered".into(),
                    color_rgba: [128, 128, 128, 64],
                    locked: true,
                    tabs: vec![TabSnapshot {
                        id: TabId(2),
                        title: "run".into(),
                        accent_rgba: None,
                        root: PaneNode::Leaf {
                            pane_id: PaneId(3),
                            surface: SurfaceRef::Terminal(TerminalId(5)),
                        },
                    }],
                    project: Some("h/o/zeughaus".into()),
                }),
            ],
            detached: vec![DetachedTerminal {
                terminal: TerminalId(4),
                title: "cargo test".into(),
            }],
        }
    }

    fn round_trip(message: Message) {
        let bytes = message.encode(42).expect("encode");
        let header = FrameHeader::decode(bytes[..FrameHeader::LEN].try_into().unwrap()).unwrap();
        assert_eq!(header.kind, message.kind());
        assert_eq!(header.request_id, 42);
        assert_eq!(header.length as usize, bytes.len() - FrameHeader::LEN);
        let decoded = Message::decode(header.kind, &bytes[FrameHeader::LEN..]).expect("decode");
        assert_eq!(decoded, message);
    }

    #[test]
    fn every_body_round_trips() {
        round_trip(Message::ControlAttach(ControlAttach {
            hello: ClientHello {
                major: MAJOR,
                minor: MINOR,
                client: ClientInstanceId::from_bytes([2; 16]),
                capabilities: vec![Capability::COMPRESSION],
                known_incarnation: None,
                known_revision: Some(3),
            },
        }));
        round_trip(Message::ControlAttached(ControlAttached {
            hello: ServerHello {
                major: MAJOR,
                minor: MINOR,
                incarnation: RunnerIncarnation::from_bytes([1; 16]),
                capabilities: vec![],
                principal: "hannes".into(),
                profiles: vec![(0, "bash".into())],
            },
            workspace: workspace(),
        }));
        for command in [
            TopologyCommand::SplitWithTerminal {
                pane: PaneId(2),
                axis: Axis::Vertical,
                profile: ProfileId::DEFAULT,
            },
            TopologyCommand::AttachTerminal {
                terminal: TerminalId(4),
                target: AttachTarget::Split {
                    pane: PaneId(2),
                    axis: Axis::Horizontal,
                },
            },
            TopologyCommand::AttachTerminal {
                terminal: TerminalId(4),
                target: AttachTarget::NewTab,
            },
            TopologyCommand::CloseTerminal {
                terminal: TerminalId(4),
            },
            TopologyCommand::OpenGraph { graph: 9 },
            TopologyCommand::NewGroup {
                name: "Group 1".into(),
                color_rgba: [1, 2, 3, 4],
            },
            TopologyCommand::MoveTab {
                tab: TabId(1),
                to: TabSlot {
                    group: Some(GroupId(2)),
                    index: u32::MAX,
                },
            },
            TopologyCommand::MergeTab {
                tab: TabId(1),
                pane: PaneId(4),
                side: Side::Top,
            },
            TopologyCommand::MovePane {
                pane: PaneId(4),
                to: PaneTarget::Beside {
                    pane: PaneId(5),
                    side: Side::Right,
                },
            },
            TopologyCommand::OpenProject {
                origin: "git.doodleshnookie.net/tuco86/zeughaus".into(),
                branch: "main".into(),
            },
        ] {
            round_trip(Message::Command(Command {
                request: RequestId(13),
                command,
            }));
        }
        round_trip(Message::CommandReply(CommandReply {
            request: RequestId(9),
            outcome: CommandOutcome::Refused {
                reason: "the graph pane stays".into(),
            },
        }));
        round_trip(Message::WorkspaceSnapshot(workspace()));
        round_trip(Message::Error(WireError {
            code: ErrorCode::Unauthorized,
            message: "no".into(),
        }));
    }

    #[test]
    fn bounds_are_checked_after_decoding() {
        let mut deep = workspace();
        let mut node = PaneNode::Leaf {
            pane_id: PaneId(1),
            surface: SurfaceRef::Graph(1),
        };
        for i in 0..MAX_TREE_DEPTH as u64 + 1 {
            node = PaneNode::Split {
                id: SplitId(i),
                axis: Axis::Horizontal,
                ratio: 0.5,
                first: Box::new(node),
                second: Box::new(PaneNode::Leaf {
                    pane_id: PaneId(1000 + i),
                    surface: SurfaceRef::Empty,
                }),
            };
        }
        let WorkspaceItem::Tab(tab) = &mut deep.items[0] else {
            unreachable!("the fixture starts with a tab")
        };
        tab.root = node;
        let bytes = postcard::to_stdvec(&deep).unwrap();
        assert_eq!(
            Message::decode(Kind::WorkspaceSnapshot, &bytes),
            Err(CodecError::Invalid("pane tree too deep"))
        );

        let mut many_groups = workspace();
        for i in 0..MAX_GROUPS as u64 {
            many_groups.items.push(WorkspaceItem::Group(GroupSnapshot {
                id: GroupId(100 + i),
                name: String::new(),
                color_rgba: [0; 4],
                locked: false,
                tabs: Vec::new(),
                project: None,
            }));
        }
        let bytes = postcard::to_stdvec(&many_groups).unwrap();
        assert_eq!(
            Message::decode(Kind::WorkspaceSnapshot, &bytes),
            Err(CodecError::Invalid("too many groups"))
        );

        let mut long_name = workspace();
        if let WorkspaceItem::Group(group) = &mut long_name.items[1] {
            group.name = "x".repeat(MAX_TITLE_BYTES + 1);
        }
        let bytes = postcard::to_stdvec(&long_name).unwrap();
        assert_eq!(
            Message::decode(Kind::WorkspaceSnapshot, &bytes),
            Err(CodecError::Invalid("group name too long"))
        );

        // The sender refuses what the receiver would: a bug on this side is
        // caught here, not by the peer ending the exchange.
        let squeezed = Command {
            request: RequestId(1),
            command: TopologyCommand::ResizeSplit {
                split: SplitId(1),
                ratio: MIN_RATIO / 2.0,
            },
        };
        assert_eq!(
            Message::Command(squeezed).encode_body(),
            Err(CodecError::Invalid("split ratio out of range"))
        );
    }

    #[test]
    fn garbage_is_a_body_error_not_a_panic() {
        assert!(matches!(
            Message::decode(Kind::WorkspaceSnapshot, &[0xff; 40]),
            Err(CodecError::Body(_))
        ));
    }
}

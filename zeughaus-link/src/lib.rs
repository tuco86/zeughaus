//! The link between a runner and its editors: everything that travels between
//! them over weida, and the identities both ends present.
//!
//! Each runner holds its own graph document and serves it on [`GRAPH_PATH`];
//! editors edit it through that exchange. Nothing a pass produces travels
//! there: a 3840x2160 RGBA frame is 33 MB, and a value that changes at frame
//! rate is not part of a document. Both travel over the same QUIC connection
//! on paths of their own, and this crate is what both ends speak -- pure data
//! and pure pixel math, no I/O, so the runtime's server and the editor's
//! client cannot disagree about the protocol.
//!
//! One listener, thirteen paths, each a different weida pattern:
//!
//! | path | pattern | carries |
//! |---|---|---|
//! | [`FEED_PATH`] | one exchange per (node, pin) | [`feed`]: scaled frames |
//! | [`EVENTS_PATH`] | pub/sub | [`events`]: outputs, node errors, edge traffic, alerts |
//! | [`SNAPSHOT_PATH`] | req/rep | [`events::Snapshot`] for a late joiner |
//! | [`TRIGGERS_PATH`] | push/pull | [`events::TriggerRequest`] from an editor |
//! | [`RUNS_PATH`] | req/rep | [`runs`]: a range of one file of one run |
//! | [`HOLD_PATH`] | req/rep | [`runs::HoldRequest`]: start no new runs |
//! | [`ACTIVITY_PATH`] | req/rep | [`activity`]: the runner's terminals, live and archived |
//! | [`PROJECTS_PATH`] | req/rep | [`projects`]: the repositories the runner's user can open |
//! | [`CI_PATH`] | req/rep | [`ci`]: channels, pipelines, machines, job transcripts |
//! | [`ENLIST_PATH`] | one long exchange per runner | [`enlist`]: a runner takes assignments from the CI and streams output |
//! | [`ARTIFACTS_PATH`] | one exchange per transfer | [`enlist::ArtifactRequest`]: a run's artifact set, streamed as chunks |
//! | [`MANUAL_PATH`] | one exchange per manual run | [`manual`]: a working-tree snapshot and its bundles |
//! | [`STATE_PATH`] | one exchange per download | [`ci::StateDownload`]: one version of a job state store |
//! | [`MUX_PATH`] | req/rep exchanges | the terminal mux (`zeughaus-mux`) |
//! | [`GRAPH_PATH`] | one long exchange per editor | [`graph`]: the document, edits and changes |
//!
//! [`credentials`] is the part both ends must agree on before any of that: the
//! files that hold the runner's identity and the client keys it trusts, and
//! the endpoint file through which a local editor finds its runner.
//!
//! [`names`], [`files`], [`maintain`] and [`agents`] are what the worker and
//! `zeughaus-cli` share on one host besides: the shape of a name, atomic
//! files, `maintain.toml` with the records of its tasks, and the clones agent
//! sessions work in.

pub mod activity;
pub mod advice;
pub mod agents;
pub mod ask;
pub mod ci;
pub mod credentials;
pub mod daemon;
pub mod enlist;
pub mod events;
pub mod feed;
pub mod files;
#[cfg(feature = "tokio")]
pub mod frame;
pub mod graph;
pub mod maintain;
pub mod manual;
pub mod names;
pub mod projects;
pub mod route;
pub mod runs;
pub mod selector;
pub mod ticket_text;
pub mod worker;

pub use activity::{
    ACTIVITY_PATH, AGENT_VAR, ActivityEntry, ActivityKind, ActivityReply, ActivityRequest,
    ActivityState, AgentRole, AgentState, AgentStatus, MAX_ACTIVITY_ENTRIES, SHOW_VAR, ShowTicket,
};
pub use advice::{AdviceView, Card, MAX_CARDS, MAX_FACTS_BYTES, NewTicket, parse_plan};
pub use ask::{
    ASK_LEASE_SECS, AskOption, AskQuestion, AskReply, AskView, check_questions, check_replies,
};
pub use ci::{
    CLAIM_LEASE_SECS, CLAUDE_CALLBACK, ChannelView, CiOverview, CiReply, CiRequest, ClaimHolder,
    ClaimSubject, ClaimView, ClaudeAccessToken, ClaudeView, DocGroup, DocKind, DocLink, DocState,
    DocView, JobDefView, JobTiming, JobView, LinkKind, MAX_CI_REPLY_BYTES, MAX_CI_REQUEST_BYTES,
    MAX_COMMENT_BYTES, MAX_COMMENTS, MAX_DOC_BYTES, MAX_DOC_TITLE_BYTES, MAX_REPORT_BYTES,
    MachineJob, MachineView, OnboardSpec, PipelineView, Planner, QueuedView, RepoDocsView,
    RepoView, SessionKind, SessionMachine, SessionState, SessionView, StateVersionView, StateView,
    TicketComment, TicketReport, TicketSuggestion, TimedLine, TransferView, Verdict, doc_groups,
    linked_from, normalize_origin, pipeline_load, query_param, report_text, responsible,
};
pub use events::{
    ErrorRow, EventsRequest, MAX_EVENT_BYTES, MAX_SNAPSHOT_BYTES, MAX_TRIGGER_BYTES, OutputRow,
    RejectionRow, RuntimeEvent, Snapshot, TOPIC_ACTIVITY, TOPIC_CI, TOPIC_EDGE, TOPIC_ERROR,
    TOPIC_MACHINE, TOPIC_OUTPUT, TriggerRequest, topic_of,
};
pub use feed::{
    FeedRequest, FrameHeader, MAX_DIMENSION, MAX_SAMPLES_PER_AXIS, ladder, scale_to_fit,
};
pub use graph::{GRAPH_MAJOR, GraphChange, GraphEdit, GraphMessage, MAX_GRAPH_FRAME_BYTES};
pub use projects::{
    MAX_PROJECTS_REPLY_BYTES, MAX_PROJECTS_REQUEST_BYTES, PROJECTS_PATH, ProjectView,
    ProjectsReply, ProjectsRequest,
};
pub use runs::{
    HoldReply, HoldRequest, MAX_HOLD_BYTES, MAX_RUN_CHUNK_BYTES, MAX_RUN_REPLY_BYTES,
    MAX_RUN_REQUEST_BYTES, RunFileReply, RunFileRequest,
};
pub use ticket_text::{
    FiledTicket, PlanSection, ProposalHeading, TicketRef, TicketText, compose_text, filing_order,
    parse_ref, plan_sections, proposal_heading, section_text, text_without_title, ticket_text,
    without_sections,
};

/// The endpoint a viewer dials for frames. Opaque to weida and matched
/// exactly, so it is the same string on both sides or nothing works.
pub const FEED_PATH: &str = "/samples";

/// Pub/Sub endpoint carrying runtime events (outputs and edge traffic).
pub const EVENTS_PATH: &str = "/events";

/// Req/Rep endpoint a late-joining editor asks for the current output set.
pub const SNAPSHOT_PATH: &str = "/snapshot";

/// Push/Pull endpoint an editor pushes manual trigger presses to.
pub const TRIGGERS_PATH: &str = "/triggers";

/// Req/Rep endpoint an editor fetches a run's files from: its log, its exit
/// record and its artifacts. On the runner that produced the run, because
/// that is the only process that holds the bytes.
pub const RUNS_PATH: &str = "/runs";

/// Req/Rep endpoint that holds and releases the runner: held, it starts no
/// new run and lets the live ones finish.
pub const HOLD_PATH: &str = "/hold";

/// Req/Rep endpoint a CI runner answers [`ci::CiRequest`]s on: its channels,
/// pipelines, machines and job transcripts. Served only by a runner that
/// runs CI.
pub const CI_PATH: &str = "/ci";

/// Req/Rep endpoint carrying every terminal-mux exchange: the control
/// stream, one stream per attached terminal and the short scrollback
/// fetches. One path so weida pools them onto one QUIC connection -- the
/// pool key includes the path, so splitting them would cost a handshake
/// each and a warm attach would stop being warm.
pub const MUX_PATH: &str = "/mux";

/// The graph document exchange: an editor attaches, receives the runner's
/// whole document and then its changes, and sends edits on the same exchange.
pub const GRAPH_PATH: &str = "/graph";

/// The exchange a runner enlists into the CI on: one long exchange per runner,
/// carrying [`enlist::FromRunner`] and [`enlist::ToRunner`] frames.
pub const ENLIST_PATH: &str = "/enlist";

/// Req/Rep endpoint a run's artifact set travels on: its manifest and the
/// blobs a side lacks, one exchange per step.
pub const ARTIFACTS_PATH: &str = "/artifacts";

/// The exchange an agent uploads a working-tree snapshot on, to run named
/// jobs of the pipeline from it: a [`manual::RunUpload`] frame and its
/// bundles in, a [`manual::RunReply`] out. Served by the CI to editors'
/// client keys, not to runners.
pub const MANUAL_PATH: &str = "/manual";

/// The exchange an agent downloads one version of a job state store on: a
/// [`ci::StateDownload`] frame in, the version's manifest and blobs out.
/// Served by the CI to editors' client keys, not to runners.
pub const STATE_PATH: &str = "/state";

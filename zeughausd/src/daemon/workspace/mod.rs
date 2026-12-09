//! A user's workspace: its structure and rules ([`structure`]), the file a
//! restarted daemon reads it back from ([`persist`]), and the control
//! exchange editors edit it through ([`control`]), in `zeughaus-mux` frames.

pub mod control;
mod frames;
pub mod persist;
pub mod structure;

pub use structure::Workspace;

/// The control exchange of a user's workspace, on `Service::Daemon`.
pub const WORKSPACE_PATH: &str = "/workspace";

//! The channel releases the CI keeps, as [`RELEASES_PATH`](crate::RELEASES_PATH)
//! serves them to hosts and editors: the release of a channel is the output
//! set of a job with `publish = true`, named by its repository, its channel
//! and its pipeline number (the build). The CI never looks inside it.
//!
//! One frame in, as postcard: [`ReleaseRequest`]. A `Latest` is answered with
//! one [`ReleaseReply`]; `Files` like a state download
//! ([`crate::enlist::ArtifactReply`]).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseRequest {
    /// Answered with one [`ReleaseReply`].
    Latest { repo: String, channel: String },
    /// Answered like a state download: `ArtifactReply::Sending`, the
    /// manifest of exactly these files as chunks and an end marker, then
    /// their blobs; or `ArtifactReply::Error`.
    Files {
        repo: String,
        channel: String,
        build: u64,
        paths: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseReply {
    /// The newest build of the channel, `None` while none is published.
    Latest {
        build: Option<u64>,
    },
    Error {
        message: String,
    },
}

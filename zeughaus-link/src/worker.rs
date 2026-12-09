//! A user's worker as its clients reach it: routed exchanges to
//! [`Service::Worker`](crate::route::Service::Worker) of a host, one per
//! request, on the paths the runner once served on its own listener.
//!
//! An exchange carries the bytes the weida pattern of that path carried:
//!
//! | path | request half | reply half |
//! |---|---|---|
//! | [`GRAPH_PATH`](crate::GRAPH_PATH) | as the graph link writes it | as the graph link reads it |
//! | [`FEED_PATH`](crate::FEED_PATH) | the encoded [`FeedRequest`](crate::FeedRequest) as one [`frame`](crate::frame::write_bytes_frame), then nothing until the viewer leaves | the frames of the feed |
//! | [`SNAPSHOT_PATH`](crate::SNAPSHOT_PATH) | nothing | one [`Snapshot`](crate::Snapshot) as JSON |
//! | [`TRIGGERS_PATH`](crate::TRIGGERS_PATH) | one [`TriggerRequest`](crate::TriggerRequest) as JSON | nothing (the end is the receipt) |
//! | [`EVENTS_PATH`](crate::EVENTS_PATH) | one [`EventsRequest`](crate::EventsRequest) as a JSON frame | [`RuntimeEvent`](crate::RuntimeEvent) JSON frames |
//! | [`HOLD_PATH`](crate::HOLD_PATH), [`RUNS_PATH`](crate::RUNS_PATH), [`PROJECTS_PATH`](crate::PROJECTS_PATH) | the request | the reply |
//! | [`WORKER_RESTART_PATH`] | nothing | nothing; the worker persists and `exec`s itself |
//!
//! A one-shot request ends its half once written; the reply half ends with
//! the reply. A long exchange (graph, feed, events) keeps its request half
//! open for as long as the caller follows: its end is how the worker learns
//! the caller left.

/// The daemon asks a worker of another build to restart into its own.
pub const WORKER_RESTART_PATH: &str = "/worker/restart";

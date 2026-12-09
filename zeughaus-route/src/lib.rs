//! Routed exchanges: a stream reaches a process that cannot be dialled
//! through nodes it parks exchanges at, as ZeroMQ's load-balancing broker
//! does (caller, then router, then backend).
//!
//! The wire is `zeughaus_link::route`. This crate is its engine:
//!
//! - [`Pool`] holds the exchanges backends parked at a router, by key, and
//!   hands the oldest to a caller ([`Pool::forward`]).
//! - [`front`] serves a node's [`ROUTE_OPEN_PATH`](zeughaus_link::route::ROUTE_OPEN_PATH):
//!   it reads a caller's `Open`, asks the node where it goes, answers and
//!   splices.
//! - [`park`] is the backend's side: it keeps exchanges parked at a router
//!   and hands each forwarded one to the backend.
//! - [`splice`] copies two streams into each other.
//! - [`Relink`] dials a local socket anew once its link went stale.
//! - [`PoolDial`] and [`OpenDial`] open routed streams for a kraxn viewer or
//!   replica.
//! - [`client::Routes`] picks the route an editor takes to a host: its own
//!   socket, a direct dial, or a CI.
//!
//! Every function that starts work spawns it on the ambient tokio runtime.

pub mod client;
mod dial;
mod front;
mod park;
mod pool;
mod relink;
mod splice;
#[cfg(test)]
mod tests;

pub use dial::{OpenDial, PoolDial, open};
pub use front::{front, parks};
pub use kraxn_weida::Duplex;
pub use park::{Parker, Pending, park};
pub use pool::{Listed, MAX_PARKED, Pool, refuse_park};
pub use relink::Relink;
pub use splice::splice;

use zeughaus_link::route::Refusal;

/// Why a routed exchange was not made: the refusal and a message for a
/// person.
pub type Refused = (Refusal, String);

/// How long a hop waits for the other end's first frame.
pub const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a forward waits for a backend to park when none is parked.
pub const PARK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Aborts a spawned task when dropped.
pub(crate) struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

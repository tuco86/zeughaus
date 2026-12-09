//! A requester's link to a local socket, dialled again once it is stale.
//!
//! weida's local transports group a peer's connections by a token the server
//! issued on the control connection, and the dialling side learns that the
//! server is gone only when a dial fails. A daemon that `exec`s itself binds
//! the same socket path again at once, so every later dial succeeds, carries
//! the old token and is reset: the link never comes back by itself. A failure
//! of the link therefore dials the address anew, which starts a new group and
//! reports `PeerEvent::Connected`. A QUIC link redials by itself and is left
//! alone.

use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::Mutex;
use weida::Requester;
use zeughaus_link::route::Open;

use crate::dial::Failure;
use crate::{Duplex, Refused};

/// The address one requester is connected to, and how often it was dialled
/// again.
pub struct Relink {
    url: String,
    local: bool,
    generation: AtomicU64,
    dialling: Mutex<()>,
}

impl Relink {
    pub fn new(url: impl Into<String>) -> Relink {
        let url = url.into();
        Relink {
            local: url.starts_with("weida+unix://") || url.starts_with("weida+pipe://"),
            url,
            generation: AtomicU64::new(0),
            dialling: Mutex::new(()),
        }
    }

    /// The link a failure is about: read before the exchange, handed to
    /// [`Relink::relink`] after it failed.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Dials the address anew, unless another failure since `seen` did
    /// already: the exchanges that failed together dial once.
    pub async fn relink(&self, requester: &Requester, seen: u64) {
        if !self.local {
            return;
        }
        let _dialling = self.dialling.lock().await;
        if self.generation() != seen {
            return;
        }
        requester.disconnect(&self.url);
        // A daemon that does not serve yet fails the dial; the next failure
        // of an exchange dials again.
        let _ = requester.connect(&self.url).await;
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Opens a routed exchange through `requester`, connected to this
    /// address, dialling it anew and trying once more when the link failed.
    pub async fn open(&self, requester: &Requester, open: &Open) -> Result<Duplex, Refused> {
        let seen = self.generation();
        match crate::dial::try_open(requester, open).await {
            Err(Failure::Link(_)) if self.local => {
                self.relink(requester, seen).await;
                crate::dial::try_open(requester, open)
                    .await
                    .map_err(Failure::refused)
            }
            other => other.map_err(Failure::refused),
        }
    }
}

//! A process of the host talking to its daemon: routed exchanges on the
//! daemon's local socket, where the kernel proves which user asks.

use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use weida::{Requester, Runtime, Trust};
use zeughaus_link::daemon;
use zeughaus_link::route::{Address, Open, ROUTE_MAJOR, ROUTE_OPEN_PATH, ROUTE_PARK_PATH, Service};
use zeughaus_route::{Duplex, Refused};

/// The daemon at a local socket.
pub struct Daemon {
    requester: Arc<Requester>,
    base: String,
}

impl Daemon {
    /// Dials the daemon at `address` (`weida+unix://<socket>/`, a pipe URL
    /// on Windows). weida redials a lost connection by itself.
    pub async fn connect(runtime: &Runtime, address: &str) -> Result<Daemon, String> {
        let base = zeughaus_route::client::base(address).to_owned();
        let requester = runtime.requester(Trust::by_address());
        requester
            .connect(&format!("{base}{ROUTE_OPEN_PATH}"))
            .await
            .map_err(|e| format!("cannot reach the daemon at {address}: {e}"))?;
        Ok(Daemon {
            requester: Arc::new(requester),
            base,
        })
    }

    /// Where this process parks its exchanges.
    pub fn park_url(&self) -> String {
        format!("{}{ROUTE_PARK_PATH}", self.base)
    }

    /// Opens a routed exchange to `path` of `to` on this host, or of the
    /// node `node` names.
    pub async fn open(
        &self,
        node: Option<String>,
        to: Address,
        path: &str,
    ) -> Result<Duplex, Refused> {
        let open = Open {
            major: ROUTE_MAJOR,
            node,
            to,
            path: path.to_owned(),
        };
        zeughaus_route::open(&self.requester, &open).await
    }

    /// One request of the daemon's local API, and its answer.
    pub async fn call<Req, Resp>(&self, path: &str, request: &Req) -> Result<Resp, String>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let to = Address {
            user: None,
            service: Service::Daemon,
        };
        let Duplex { mut to, mut from } = self
            .open(None, to, path)
            .await
            .map_err(|(reason, message)| format!("{path}: {reason}: {message}"))?;
        daemon::write(&mut to, request).await?;
        to.shutdown().await.map_err(|e| format!("{path}: {e}"))?;
        daemon::read::<_, Result<Resp, String>>(&mut from)
            .await?
            .ok_or_else(|| format!("{path}: the daemon ended without an answer"))?
    }
}

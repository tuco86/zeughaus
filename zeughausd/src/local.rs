//! A process of the host talking to its daemon: routed exchanges on the
//! daemon's local socket, where the kernel proves which user asks.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use weida::{Requester, Runtime, Trust};
use zeughaus_link::daemon::{self, DAEMON_WATCH_PATH};
use zeughaus_link::route::{Address, Open, ROUTE_MAJOR, ROUTE_OPEN_PATH, ROUTE_PARK_PATH, Service};
use zeughaus_route::{Duplex, Refused, Relink};

/// The shortest and longest wait before the watch is opened again.
const WATCH_RETRY_MIN: Duration = Duration::from_millis(250);
const WATCH_RETRY_MAX: Duration = Duration::from_secs(5);

/// The daemon at a local socket.
pub struct Daemon {
    requester: Arc<Requester>,
    relink: Relink,
    base: String,
}

impl Daemon {
    /// Dials the daemon at `address` (`weida+unix://<socket>/`, a pipe URL
    /// on Windows). A link that failed under an exchange is dialled anew
    /// ([`Relink`]).
    pub async fn connect(runtime: &Runtime, address: &str) -> Result<Daemon, String> {
        let base = zeughaus_route::client::base(address).to_owned();
        let url = format!("{base}{ROUTE_OPEN_PATH}");
        let requester = runtime.requester(Trust::by_address());
        requester
            .connect(&url)
            .await
            .map_err(|e| format!("cannot reach the daemon at {address}: {e}"))?;
        Ok(Daemon {
            requester: Arc::new(requester),
            relink: Relink::new(url),
            base,
        })
    }

    /// Keeps an exchange open on the daemon's `DAEMON_WATCH_PATH`, so that
    /// a daemon that restarted is dialled anew at once, and [`Daemon::events`]
    /// reports it, rather than at the next exchange that fails.
    pub fn watch(self: &Arc<Self>) {
        let daemon = Arc::clone(self);
        tokio::spawn(async move {
            let to = Address {
                user: None,
                service: Service::Daemon,
            };
            let mut delay = WATCH_RETRY_MIN;
            loop {
                let opened = Instant::now();
                // A refusal dials nothing: the link answered.
                if let Ok(Duplex { to: _to, mut from }) =
                    daemon.open(None, to.clone(), DAEMON_WATCH_PATH).await
                {
                    let seen = daemon.relink.generation();
                    let mut sink = [0u8; 16];
                    while matches!(from.read(&mut sink).await, Ok(n) if n > 0) {}
                    daemon.relink.relink(&daemon.requester, seen).await;
                }
                if opened.elapsed() >= WATCH_RETRY_MAX {
                    delay = WATCH_RETRY_MIN;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(WATCH_RETRY_MAX);
            }
        });
    }

    /// Where this process parks its exchanges.
    pub fn park_url(&self) -> String {
        format!("{}{ROUTE_PARK_PATH}", self.base)
    }

    /// What becomes of the connection to the daemon: a `Connected` after a
    /// loss is a daemon that came back, and knows nothing it was told before.
    pub fn events(&self) -> weida::PeerEvents {
        self.requester.events()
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
        self.relink.open(&self.requester, &open).await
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

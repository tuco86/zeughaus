//! The worker's endpoints, served from exchanges it parks at its host's
//! daemon instead of from a listener of its own: every forwarded exchange
//! goes to the handler of its path.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use weida::Requester;
use zeughaus_link::route::{Access, Backend, Caller, Park, ROUTE_MAJOR, Refusal};
use zeughaus_route::{Duplex, Parker};

/// How many exchanges the worker keeps parked: a long one (an editor's
/// graph, events, a feed) holds one until it ends, and the daemon waits for
/// a new park when none is left.
const PARKED: usize = 4;

/// One forwarded exchange.
pub struct Exchange {
    pub caller: Caller,
    pub access: Access,
    /// What the caller writes.
    pub from: Box<dyn AsyncRead + Send + Unpin>,
    /// What the caller reads.
    pub to: Box<dyn AsyncWrite + Send + Unpin>,
}

impl Exchange {
    /// Who the caller is, as logs and the graph's edit history name it.
    pub fn principal(&self) -> String {
        principal(&self.caller)
    }

    /// The request of a one-shot exchange: what the caller wrote before it
    /// ended its half, at most `max` bytes.
    pub async fn request(&mut self, max: usize) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        (&mut self.from)
            .take(max as u64 + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|e| format!("read: {e}"))?;
        if body.len() > max {
            return Err(format!("a request above {max} bytes"));
        }
        Ok(body)
    }

    /// Writes the reply of a one-shot exchange and ends it.
    pub async fn reply(mut self, bytes: &[u8]) -> Result<(), String> {
        self.to
            .write_all(bytes)
            .await
            .map_err(|e| format!("write: {e}"))?;
        self.to.shutdown().await.map_err(|e| format!("finish: {e}"))
    }

    /// Resolves once the caller is gone: its half ended or broke. For a
    /// long exchange whose caller writes nothing more after its request.
    pub async fn gone(mut from: Box<dyn AsyncRead + Send + Unpin>) {
        let mut sink = [0u8; 256];
        loop {
            match from.read(&mut sink).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }
}

/// How a caller is named: its key's fingerprint, the CI it came through, or
/// the local user id.
pub fn principal(caller: &Caller) -> String {
    match caller {
        Caller::Key(key)
        | Caller::Ci {
            on_behalf: Some(key),
            ..
        } => key.clone(),
        Caller::Ci {
            ci,
            on_behalf: None,
        } => format!("ci {ci}"),
        Caller::Local { uid } => format!("local:{uid}"),
    }
}

pub type Handler = Arc<dyn Fn(Exchange) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A handler from an async function of an exchange.
pub fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Exchange) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move |exchange| Box::pin(f(exchange)))
}

/// A path and whether it changes something, which takes control.
pub struct Route {
    pub handler: Handler,
    pub control: bool,
}

/// Keeps [`PARKED`] exchanges parked at the daemon through `requester`,
/// connected to `park_url`, and serves each forwarded one by its path.
pub fn serve(
    requester: Requester,
    park_url: String,
    build: u64,
    routes: BTreeMap<&'static str, Route>,
) -> Parker {
    let routes = Arc::new(routes);
    zeughaus_route::park(
        requester,
        park_url,
        Park {
            major: ROUTE_MAJOR,
            backend: Backend::Worker { build },
        },
        PARKED,
        move |forward, pending| {
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let Some(route) = routes.get(forward.path.as_str()) else {
                    let message = format!("the worker serves no {}", forward.path);
                    pending.refuse(Refusal::UnknownPath, message).await;
                    return;
                };
                if route.control && forward.access != Access::Control {
                    let message = format!("{} takes control", forward.path);
                    pending.refuse(Refusal::Denied, message).await;
                    return;
                }
                let Ok(Duplex { to, from }) = pending.accept().await else {
                    return;
                };
                (route.handler)(Exchange {
                    caller: forward.caller,
                    access: forward.access,
                    from,
                    to,
                })
                .await;
            });
        },
    )
}

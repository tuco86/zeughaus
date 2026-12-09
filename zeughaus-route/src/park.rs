use std::sync::Arc;
use std::time::Duration;

use kraxn_weida::Finishing;
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use weida::{IncomingTransfer, PeerEvent, Requester, TransferMeta};
use zeughaus_link::route::{self, Answer, Forward, Park, Parked, Refusal};

use crate::{AbortOnDrop, Duplex};

/// The shortest and longest wait before a failed park is tried again.
const RETRY_MIN: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(5);

/// A forwarded exchange its backend has not answered yet.
pub struct Pending {
    to: Finishing,
    from: IncomingTransfer,
}

impl Pending {
    /// Accepts it: the caller gets `Answer::Accepted`, and the stream is
    /// the backend's.
    pub async fn accept(mut self) -> Result<Duplex, String> {
        route::write(&mut self.to, &Answer::Accepted).await?;
        Ok(Duplex::new(self.to, self.from))
    }

    /// Refuses it: the caller gets the refusal and the end.
    pub async fn refuse(mut self, reason: Refusal, message: impl Into<String>) {
        let answer = Answer::Refused {
            reason,
            message: message.into(),
        };
        if route::write(&mut self.to, &answer).await.is_ok() {
            let _ = self.to.shutdown().await;
        }
    }
}

/// Keeps exchanges parked at a router; dropping it stops parking and drops
/// the exchanges still parked.
pub struct Parker {
    _tasks: Vec<AbortOnDrop>,
}

/// Keeps `count` exchanges parked through `requester`, connected to a
/// router's `ROUTE_PARK_PATH` at `url`, each opened with `park`. Every
/// forwarded one goes to `serve` with its `Forward`, and a new one is parked
/// in its place. A park that fails is tried again, at once when the
/// requester connects again.
pub fn park<F>(requester: Requester, url: String, park: Park, count: usize, serve: F) -> Parker
where
    F: Fn(Forward, Pending) + Send + Sync + 'static,
{
    let requester = Arc::new(requester);
    let serve = Arc::new(serve);
    let connected = Arc::new(Notify::new());
    let mut tasks = Vec::with_capacity(count + 1);
    {
        let (requester, connected) = (Arc::clone(&requester), Arc::clone(&connected));
        tasks.push(AbortOnDrop(tokio::spawn(async move {
            let mut events = requester.events();
            while let Some(event) = events.recv().await {
                match event {
                    PeerEvent::Connected { .. } => connected.notify_waiters(),
                    // The runtime stopped redialling: dial again, so a
                    // router that comes back is found.
                    PeerEvent::GaveUp { .. } => {
                        let _ = requester.connect(&url).await;
                    }
                    _ => {}
                }
            }
        })));
    }
    for _ in 0..count {
        let (requester, park, serve, connected) = (
            Arc::clone(&requester),
            park.clone(),
            Arc::clone(&serve),
            Arc::clone(&connected),
        );
        tasks.push(AbortOnDrop(tokio::spawn(async move {
            let mut delay = RETRY_MIN;
            loop {
                match park_once(&requester, &park).await {
                    Some((forward, pending)) => {
                        serve(forward, pending);
                        delay = RETRY_MIN;
                    }
                    None => {
                        let woken = connected.notified();
                        let _ = tokio::time::timeout(delay, woken).await;
                        delay = (delay * 2).min(RETRY_MAX);
                    }
                }
            }
        })));
    }
    Parker { _tasks: tasks }
}

/// Parks one exchange and waits until it is used: the `Forward` and the
/// pending exchange, or `None` when it failed or was refused.
async fn park_once(requester: &Requester, park: &Park) -> Option<(Forward, Pending)> {
    let (to, reply) = requester.open(TransferMeta::default()).await.ok()?;
    let mut to = Finishing(Some(to));
    route::write(&mut to, park).await.ok()?;
    let mut from = reply.recv().await.ok()?;
    match route::read::<_, Parked>(&mut from).await {
        Ok(Some(Parked::Forward(forward))) => Some((forward, Pending { to, from })),
        _ => None,
    }
}

use std::sync::Arc;
use std::time::Duration;

use kraxn_weida::Finishing;
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use weida::{IncomingTransfer, PeerEvent, Requester, TransferMeta};
use zeughaus_link::route::{self, Answer, Forward, Park, Parked, Refusal};

use crate::{AbortOnDrop, Duplex, Relink};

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
/// requester connects again; one whose link failed on a local socket dials
/// it anew first ([`Relink`]).
pub fn park<F>(requester: Requester, url: String, park: Park, count: usize, serve: F) -> Parker
where
    F: Fn(Forward, Pending) + Send + Sync + 'static,
{
    let requester = Arc::new(requester);
    let relink = Arc::new(Relink::new(url.clone()));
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
        let (requester, relink, park, serve, connected) = (
            Arc::clone(&requester),
            Arc::clone(&relink),
            park.clone(),
            Arc::clone(&serve),
            Arc::clone(&connected),
        );
        tasks.push(AbortOnDrop(tokio::spawn(async move {
            let mut delay = RETRY_MIN;
            loop {
                let seen = relink.generation();
                let failed = match park_once(&requester, &park).await {
                    Parking::Forwarded(forwarded) => {
                        let (forward, pending) = *forwarded;
                        serve(forward, pending);
                        delay = RETRY_MIN;
                        continue;
                    }
                    Parking::Refused => false,
                    Parking::Failed => true,
                };
                if failed {
                    relink.relink(&requester, seen).await;
                }
                let woken = connected.notified();
                let _ = tokio::time::timeout(delay, woken).await;
                delay = (delay * 2).min(RETRY_MAX);
            }
        })));
    }
    Parker { _tasks: tasks }
}

/// How one park ended.
enum Parking {
    /// A caller uses it.
    Forwarded(Box<(Forward, Pending)>),
    /// The router did not take it.
    Refused,
    /// The link to the router failed under it.
    Failed,
}

/// Parks one exchange and waits until it is used.
async fn park_once(requester: &Requester, park: &Park) -> Parking {
    let Ok((to, reply)) = requester.open(TransferMeta::default()).await else {
        return Parking::Failed;
    };
    let mut to = Finishing(Some(to));
    if route::write(&mut to, park).await.is_err() {
        return Parking::Failed;
    }
    let Ok(mut from) = reply.recv().await else {
        return Parking::Failed;
    };
    match route::read::<_, Parked>(&mut from).await {
        Ok(Some(Parked::Forward(forward))) => {
            Parking::Forwarded(Box::new((forward, Pending { to, from })))
        }
        Ok(Some(Parked::Refused { .. })) => Parking::Refused,
        Ok(None) | Err(_) => Parking::Failed,
    }
}

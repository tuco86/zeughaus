use std::pin::Pin;
use std::sync::Arc;

use kraxn_weida::{Dial, Error, Finishing};
use weida::{Requester, TransferMeta};
use zeughaus_link::route::{self, Answer, Forward, Open, Refusal};

use crate::{ANSWER_WAIT, Duplex, PARK_WAIT, Pool, Refused};

/// Why an exchange was not made.
pub(crate) enum Failure {
    /// The node answered with a refusal, or did not answer in time.
    Refused(Refused),
    /// The link to the node failed under the exchange.
    Link(String),
}

impl Failure {
    pub(crate) fn refused(self) -> Refused {
        match self {
            Failure::Refused(refused) => refused,
            Failure::Link(message) => (Refusal::Unreachable, message),
        }
    }
}

/// Opens a routed exchange through `requester`, connected to a node's
/// `ROUTE_OPEN_PATH`: the stream to the backend once the node answered
/// `Accepted`.
pub async fn open(requester: &Requester, open: &Open) -> Result<Duplex, Refused> {
    try_open(requester, open).await.map_err(Failure::refused)
}

pub(crate) async fn try_open(requester: &Requester, open: &Open) -> Result<Duplex, Failure> {
    let silent = |_| Failure::Refused((Refusal::Unreachable, "the node did not answer".to_owned()));
    let (to, reply) = requester
        .open(TransferMeta::default())
        .await
        .map_err(|e| Failure::Link(e.to_string()))?;
    let mut to = Finishing(Some(to));
    route::write(&mut to, open).await.map_err(Failure::Link)?;
    let mut from = tokio::time::timeout(ANSWER_WAIT, reply.recv())
        .await
        .map_err(silent)?
        .map_err(|e| Failure::Link(e.to_string()))?;
    let answer = tokio::time::timeout(ANSWER_WAIT, route::read::<_, Answer>(&mut from))
        .await
        .map_err(silent)?
        .map_err(Failure::Link)?;
    match answer {
        Some(Answer::Accepted) => Ok(Duplex::new(to, from)),
        Some(Answer::Refused { reason, message }) => Err(Failure::Refused((reason, message))),
        None => Err(Failure::Link("the node ended the exchange".to_owned())),
    }
}

fn refused((reason, message): Refused) -> Error {
    Error::Io(std::io::Error::other(format!("{reason}: {message}")))
}

/// Opens every stream as one `Open` through a node's front.
pub struct OpenDial {
    pub requester: Arc<Requester>,
    pub open: Open,
}

impl Dial for OpenDial {
    fn open(&self) -> Pin<Box<dyn Future<Output = Result<Duplex, Error>> + Send + '_>> {
        Box::pin(async move { open(&self.requester, &self.open).await.map_err(refused) })
    }
}

/// Opens every stream as one `Forward` to the exchanges parked under `key`.
pub struct PoolDial<K> {
    pub pool: Pool<K>,
    pub key: K,
    pub forward: Forward,
}

impl<K: Ord + Clone + Send + Sync + 'static> Dial for PoolDial<K> {
    fn open(&self) -> Pin<Box<dyn Future<Output = Result<Duplex, Error>> + Send + '_>> {
        Box::pin(async move {
            self.pool
                .forward(&self.key, self.forward.clone(), PARK_WAIT)
                .await
                .map_err(refused)
        })
    }
}

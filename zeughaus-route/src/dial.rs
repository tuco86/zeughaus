use std::pin::Pin;
use std::sync::Arc;

use kraxn_weida::{Dial, Error, Finishing};
use weida::{Requester, TransferMeta};
use zeughaus_link::route::{self, Answer, Forward, Open, Refusal};

use crate::{ANSWER_WAIT, Duplex, PARK_WAIT, Pool, Refused};

/// Opens a routed exchange through `requester`, connected to a node's
/// `ROUTE_OPEN_PATH`: the stream to the backend once the node answered
/// `Accepted`.
pub async fn open(requester: &Requester, open: &Open) -> Result<Duplex, Refused> {
    let unreachable = |e: String| (Refusal::Unreachable, e);
    let (to, reply) = requester
        .open(TransferMeta::default())
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    let mut to = Finishing(Some(to));
    route::write(&mut to, open).await.map_err(unreachable)?;
    let mut from = tokio::time::timeout(ANSWER_WAIT, reply.recv())
        .await
        .map_err(|_| unreachable("the node did not answer".to_owned()))?
        .map_err(|e| unreachable(e.to_string()))?;
    let answer = tokio::time::timeout(ANSWER_WAIT, route::read::<_, Answer>(&mut from))
        .await
        .map_err(|_| unreachable("the node did not answer".to_owned()))?
        .map_err(unreachable)?;
    match answer {
        Some(Answer::Accepted) => Ok(Duplex::new(to, from)),
        Some(Answer::Refused { reason, message }) => Err((reason, message)),
        None => Err(unreachable("the node ended the exchange".to_owned())),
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

use std::sync::Arc;

use kraxn_weida::Finishing;
use tokio::io::AsyncWriteExt;
use weida::{ErrorCode, IncomingRequest, IncomingTransfer, PeerIdentity, Replier, TransferMeta};
use zeughaus_link::route::{self, Answer, Open, Park, ROUTE_MAJOR, Refusal};

use crate::{ANSWER_WAIT, Duplex, Refused, refuse_park, splice};

/// Serves a node's front: every exchange `replier` accepts starts with an
/// `Open`, which `resolve` turns into a stream to the backend, with the
/// caller's proved identity. The caller gets `Answer::Accepted` and the
/// two streams are spliced, or the refusal and the end.
pub fn front<F, Fut>(replier: Replier, resolve: F)
where
    F: Fn(Option<PeerIdentity>, Open) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Duplex, Refused>> + Send + 'static,
{
    let resolve = Arc::new(resolve);
    tokio::spawn(async move {
        while let Ok(request) = replier.accept().await {
            let resolve = Arc::clone(&resolve);
            tokio::spawn(async move { serve_open(request, &*resolve).await });
        }
    });
}

async fn serve_open<F, Fut>(mut request: IncomingRequest, resolve: &F)
where
    F: Fn(Option<PeerIdentity>, Open) -> Fut,
    Fut: Future<Output = Result<Duplex, Refused>>,
{
    let peer = request.meta().peer.clone();
    let mut from = request.take_body();
    let open = tokio::time::timeout(ANSWER_WAIT, route::read::<_, Open>(&mut from)).await;
    let Ok(Ok(Some(open))) = open else {
        request.refuse(ErrorCode::Rejected).await;
        return;
    };
    let resolved = if open.major == ROUTE_MAJOR {
        resolve(peer, open).await
    } else {
        Err((
            Refusal::Unsupported,
            format!(
                "route protocol {} asked, this node speaks {ROUTE_MAJOR}",
                open.major
            ),
        ))
    };
    let Ok(to) = request.reply(TransferMeta::default()).await else {
        return;
    };
    let mut to = Finishing(Some(to));
    match resolved {
        Ok(backend) => {
            if route::write(&mut to, &Answer::Accepted).await.is_ok() {
                splice(Duplex::new(to, from), backend).await;
            }
        }
        Err((reason, message)) => {
            if route::write(&mut to, &Answer::Refused { reason, message })
                .await
                .is_ok()
            {
                let _ = to.shutdown().await;
            }
        }
    }
}

/// Accepts the parks `replier` takes: each one's `Park` frame is read and
/// handed to `admit` with the backend's proved identity, the request and its
/// request half after the frame. `admit` puts it into a pool or refuses it
/// with [`refuse_park`]. An exchange whose first frame is no `Park` of this
/// protocol is refused.
pub fn parks<F>(replier: Replier, admit: F)
where
    F: Fn(Option<PeerIdentity>, Park, Box<IncomingRequest>, IncomingTransfer)
        + Send
        + Sync
        + 'static,
{
    let admit = Arc::new(admit);
    tokio::spawn(async move {
        while let Ok(mut request) = replier.accept().await {
            let admit = Arc::clone(&admit);
            tokio::spawn(async move {
                let peer = request.meta().peer.clone();
                let mut from = request.take_body();
                let park =
                    tokio::time::timeout(ANSWER_WAIT, route::read::<_, Park>(&mut from)).await;
                let request = Box::new(request);
                match park {
                    Ok(Ok(Some(park))) if park.major == ROUTE_MAJOR => {
                        admit(peer, park, request, from)
                    }
                    Ok(Ok(Some(park))) => {
                        refuse_park(
                            request,
                            Refusal::Unsupported,
                            format!(
                                "route protocol {} parked, this node speaks {ROUTE_MAJOR}",
                                park.major
                            ),
                        )
                        .await
                    }
                    _ => (*request).refuse(ErrorCode::Rejected).await,
                }
            });
        }
    });
}

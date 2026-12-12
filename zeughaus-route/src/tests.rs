use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use weida::{Requester, Runtime, RuntimeConfig, TransferMeta, Trust};
use zeughaus_link::route::{
    self, Access, Address, Backend, Caller, Forward, Open, Park, Parked, ROUTE_MAJOR,
    ROUTE_OPEN_PATH, ROUTE_PARK_PATH, Refusal, Service,
};

use crate::{Duplex, MAX_PARKED, Parker, Pending, Pool, Refused, front, open, park, parks};

static BUS: AtomicU64 = AtomicU64::new(0);

const KEY: &str = "backend";

fn to() -> Address {
    Address {
        user: Some("hannes".into()),
        service: Service::Session(1),
    }
}

fn open_frame(path: &str) -> Open {
    Open {
        major: ROUTE_MAJOR,
        node: None,
        to: to(),
        path: path.into(),
    }
}

fn park_frame() -> Park {
    Park {
        major: ROUTE_MAJOR,
        backend: Backend::Session(1),
    }
}

/// A router on an in-process bus: parks go into one pool under `KEY`, opens
/// are forwarded to it, waiting `wait` for a park.
struct Router {
    runtime: Runtime,
    bus: String,
    pool: Pool<String>,
    _listener: weida::Listener,
    _binding: weida::LocalBinding,
}

impl Router {
    fn new(wait: Duration) -> Router {
        let runtime = Runtime::new(RuntimeConfig::default()).unwrap();
        let listener = runtime.listener();
        let bus = format!("route-test-{}", BUS.fetch_add(1, Ordering::Relaxed));
        let binding = listener.bind_inproc(&bus).unwrap();
        let pool = Pool::<String>::new();
        {
            let pool = pool.clone();
            parks(
                listener.replier(ROUTE_PARK_PATH).unwrap(),
                move |_, park, request, from| pool.park(KEY.into(), request, from, park),
            );
        }
        {
            let pool = pool.clone();
            front(
                listener.replier(ROUTE_OPEN_PATH).unwrap(),
                move |_, open: Open| {
                    let pool = pool.clone();
                    async move {
                        let forward = Forward {
                            caller: Caller::Local {
                                user: "hannes".into(),
                            },
                            to: open.to,
                            access: Access::Control,
                            path: open.path,
                        };
                        pool.forward(&KEY.to_owned(), forward, wait).await
                    }
                },
            );
        }
        Router {
            runtime,
            bus,
            pool,
            _listener: listener,
            _binding: binding,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("weida+inproc://{}{path}", self.bus)
    }

    async fn requester(&self, path: &str) -> Requester {
        let requester = self.runtime.requester(Trust::by_address());
        requester.connect(&self.url(path)).await.unwrap();
        requester
    }

    /// A backend that serves every forward with `serve`.
    async fn backend(
        &self,
        count: usize,
        serve: impl Fn(Forward, Pending) + Send + Sync + 'static,
    ) -> Parker {
        let requester = self.requester(ROUTE_PARK_PATH).await;
        park(
            requester,
            self.url(ROUTE_PARK_PATH),
            park_frame(),
            count,
            serve,
        )
    }

    async fn open(&self, path: &str) -> Result<Duplex, Refused> {
        let requester = self.requester(ROUTE_OPEN_PATH).await;
        open(&requester, &open_frame(path)).await
    }

    async fn parked(&self, n: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.pool.parked(&KEY.to_owned()) < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the backend parks");
    }
}

/// Accepts every forward and echoes it back, ending when the caller ends.
fn echo(forward: Forward, pending: Pending) {
    assert_eq!(forward.path, "/echo");
    tokio::spawn(async move {
        let Duplex { mut to, mut from } = pending.accept().await.unwrap();
        tokio::io::copy(&mut from, &mut to).await.unwrap();
        to.shutdown().await.unwrap();
    });
}

/// Writes `bytes` and finishes, while reading what comes back to its end.
async fn exchange(duplex: Duplex, bytes: Vec<u8>) -> Vec<u8> {
    let Duplex { mut to, mut from } = duplex;
    let writer = tokio::spawn(async move {
        to.write_all(&bytes).await.unwrap();
        to.shutdown().await.unwrap();
    });
    let mut back = Vec::new();
    from.read_to_end(&mut back).await.unwrap();
    writer.await.unwrap();
    back
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exchange_reaches_a_parked_backend_and_ends_with_its_caller() {
    let router = Router::new(Duration::from_secs(5));
    let _backend = router.backend(2, echo).await;
    router.parked(2).await;
    let bytes: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let duplex = router.open("/echo").await.unwrap();
    assert_eq!(exchange(duplex, bytes.clone()).await, bytes);
    // A used exchange is replaced by a new park.
    router.parked(2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_refusal_reaches_the_caller() {
    let router = Router::new(Duration::from_secs(5));
    let _backend = router
        .backend(1, |_, pending: Pending| {
            tokio::spawn(pending.refuse(Refusal::UnknownPath, "no such path"));
        })
        .await;
    router.parked(1).await;
    let refused = router.open("/nothing").await.err().unwrap();
    assert_eq!(refused, (Refusal::UnknownPath, "no such path".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_parked_is_unreachable() {
    let router = Router::new(Duration::from_millis(50));
    let refused = router.open("/echo").await.err().unwrap();
    assert_eq!(refused.0, Refusal::Unreachable);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_protocol_major_is_unsupported() {
    let router = Router::new(Duration::from_millis(50));
    let requester = router.requester(ROUTE_OPEN_PATH).await;
    let mut frame = open_frame("/echo");
    frame.major = ROUTE_MAJOR + 1;
    let refused = open(&requester, &frame).await.err().unwrap();
    assert_eq!(refused.0, Refusal::Unsupported);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_that_went_away_is_skipped_for_one_that_is_parked() {
    let router = Router::new(Duration::from_secs(5));
    let gone = router.backend(2, echo).await;
    router.parked(2).await;
    drop(gone);
    let _backend = router.backend(1, echo).await;
    let duplex = router.open("/echo").await.unwrap();
    assert_eq!(exchange(duplex, b"after".to_vec()).await, b"after");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_park_past_the_bound_is_refused_busy() {
    let router = Router::new(Duration::from_secs(5));
    let requester = router.requester(ROUTE_PARK_PATH).await;
    let mut held = Vec::new();
    for _ in 0..MAX_PARKED {
        let (mut to, reply) = requester.open(TransferMeta::default()).await.unwrap();
        route::write(&mut to, &park_frame()).await.unwrap();
        held.push((to, reply));
    }
    router.parked(MAX_PARKED).await;
    let (mut to, reply) = requester.open(TransferMeta::default()).await.unwrap();
    route::write(&mut to, &park_frame()).await.unwrap();
    let mut from = reply.recv().await.unwrap();
    let parked = route::read::<_, Parked>(&mut from).await.unwrap();
    assert!(
        matches!(
            parked,
            Some(Parked::Refused {
                reason: Refusal::Busy,
                ..
            })
        ),
        "{parked:?}"
    );
    assert_eq!(router.pool.parked(&KEY.to_owned()), MAX_PARKED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_caller_cancels_the_backend() {
    let router = Router::new(Duration::from_secs(5));
    let (ended, mut ended_rx) = tokio::sync::mpsc::unbounded_channel();
    let _backend = router
        .backend(1, move |_, pending: Pending| {
            let ended = ended.clone();
            tokio::spawn(async move {
                // Its own half stays open: only the caller ends the stream.
                let Duplex { mut from, to } = pending.accept().await.unwrap();
                let mut sink = Vec::new();
                let _ = from.read_to_end(&mut sink).await;
                let _ = ended.send(sink);
                drop(to);
            });
        })
        .await;
    router.parked(1).await;
    let Duplex { mut to, from } = router.open("/echo").await.unwrap();
    to.write_all(b"partial").await.unwrap();
    to.flush().await.unwrap();
    // Dropped without a shutdown, while the backend writes nothing: the
    // backend's stream ends all the same.
    drop((to, from));
    tokio::time::timeout(Duration::from_secs(5), ended_rx.recv())
        .await
        .expect("the backend's stream ends")
        .unwrap();
}

#[cfg(unix)]
mod io {
    use super::*;
    use crate::Duplex;

    /// Caller, then a front node, then a router, then the backend, over
    /// `weida+unix` sockets: 1 MiB goes there and back through all of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn chain() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(RuntimeConfig::default()).unwrap();
        let unix = |name: &str| {
            let path = dir.path().join(name);
            let mut url = String::from("weida+unix://");
            for b in path.to_str().unwrap().bytes() {
                if b.is_ascii_alphanumeric() || b"._-".contains(&b) {
                    url.push(char::from(b));
                } else {
                    url.push_str(&format!("%{b:02X}"));
                }
            }
            (path, url)
        };

        // The router: parks of the backend, forwarded on open.
        let (router_path, router_url) = unix("router.sock");
        let router = runtime.listener();
        let _router_binding = router.bind_unix(&router_path).unwrap();
        let pool = Pool::<String>::new();
        {
            let parked = pool.clone();
            parks(
                router.replier(ROUTE_PARK_PATH).unwrap(),
                move |_, park, request, from| parked.park(KEY.into(), request, from, park),
            );
            let pool = pool.clone();
            front(
                router.replier(ROUTE_OPEN_PATH).unwrap(),
                move |_, open: Open| {
                    let pool = pool.clone();
                    async move {
                        let forward = Forward {
                            caller: Caller::Local {
                                user: "zeughaus".into(),
                            },
                            to: open.to,
                            access: Access::Control,
                            path: open.path,
                        };
                        pool.forward(&KEY.to_owned(), forward, Duration::from_secs(5))
                            .await
                    }
                },
            );
        }

        // The front node: every open goes on to the router.
        let (front_path, front_url) = unix("front.sock");
        let front_node = runtime.listener();
        let _front_binding = front_node.bind_unix(&front_path).unwrap();
        let onward = std::sync::Arc::new(runtime.requester(Trust::by_address()));
        onward
            .connect(&format!("{router_url}{ROUTE_OPEN_PATH}"))
            .await
            .unwrap();
        front(
            front_node.replier(ROUTE_OPEN_PATH).unwrap(),
            move |_, open: Open| {
                let onward = std::sync::Arc::clone(&onward);
                async move { crate::open(&onward, &open).await }
            },
        );

        // The backend.
        let parking = runtime.requester(Trust::by_address());
        let park_url = format!("{router_url}{ROUTE_PARK_PATH}");
        parking.connect(&park_url).await.unwrap();
        let _backend = park(parking, park_url, park_frame(), 2, echo);
        tokio::time::timeout(Duration::from_secs(5), async {
            while pool.parked(&KEY.to_owned()) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        let caller = runtime.requester(Trust::by_address());
        caller
            .connect(&format!("{front_url}{ROUTE_OPEN_PATH}"))
            .await
            .unwrap();
        let duplex: Duplex = open(&caller, &open_frame("/echo")).await.unwrap();
        let bytes: Vec<u8> = (0..(1u32 << 20)).map(|i| (i * 7) as u8).collect();
        assert_eq!(exchange(duplex, bytes.clone()).await, bytes);
    }
}

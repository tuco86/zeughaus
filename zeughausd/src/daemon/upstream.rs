//! The host at its CIs: exchanges parked at each CI's router, which carry
//! editors and the CI itself to this host's users, and the upward relay
//! that carries a worker's `/enlist` and `/artifacts` to its CI.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use weida::{ClientTls, Identity, Requester, TransferMeta, Trust};
use zeughaus_link::route::{
    self, Backend, Caller, Forward, Park, ROUTE_MAJOR, ROUTE_PARK_PATH, Refusal, Via,
};
use zeughaus_route::client::base;
use zeughaus_route::{Duplex, Parker, Pending, Refused, splice};

use super::Daemon;
use super::config::Ci;

/// How many exchanges this host keeps parked at each CI.
const PARKED: usize = 4;

/// The longest wait before a CI that cannot be dialled is dialled again.
const DIAL_RETRY_MAX: Duration = Duration::from_secs(30);

/// What keeps the parks alive; dropping it stops parking.
pub struct Upstream {
    _parkers: Arc<Mutex<Vec<Parker>>>,
}

/// The upward relay: the identity the host presents to its CIs and the
/// requesters opened with it, by CI fingerprint and path.
pub struct Relays {
    identity: Identity,
    requesters: Mutex<HashMap<(String, String), Arc<Requester>>>,
}

impl Relays {
    pub fn new(identity: Identity) -> Relays {
        Relays {
            identity,
            requesters: Mutex::new(HashMap::new()),
        }
    }

    fn tls(&self) -> ClientTls {
        ClientTls::new(Trust::by_address()).with_identity(self.identity.clone())
    }
}

/// Parks [`PARKED`] exchanges at every configured CI, as this host.
pub fn start(daemon: &Arc<Daemon>) -> Upstream {
    let parkers = Arc::new(Mutex::new(Vec::new()));
    let shared = &daemon.shared;
    let park = Park {
        major: ROUTE_MAJOR,
        backend: Backend::Host {
            alias: shared.alias.clone(),
            addresses: shared.config.announce.clone(),
            users: daemon.users.keys().cloned().collect(),
            build: shared.build,
        },
    };
    for ci in &shared.config.ci {
        let requester = shared.runtime.requester(shared.relays.tls());
        let url = format!("{}{ROUTE_PARK_PATH}", base(&ci.url));
        let (daemon, park, ci, parkers) = (
            Arc::clone(daemon),
            park.clone(),
            ci.clone(),
            Arc::clone(&parkers),
        );
        tokio::spawn(async move {
            // The first dial: weida redials a connection it once had.
            let mut delay = Duration::from_secs(1);
            while let Err(e) = requester.connect(&url).await {
                eprintln!("[upstream] cannot reach the CI at {url}: {e}");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(DIAL_RETRY_MAX);
            }
            eprintln!("[upstream] parked at {url}");
            let parker =
                zeughaus_route::park(requester, url, park, PARKED, move |forward, pending| {
                    tokio::spawn(forwarded(Arc::clone(&daemon), ci.clone(), forward, pending));
                });
            parkers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(parker);
        });
    }
    Upstream { _parkers: parkers }
}

/// An exchange a CI forwarded: for a client key the CI vouches for, or for
/// the CI itself.
async fn forwarded(daemon: Arc<Daemon>, ci: Ci, forward: Forward, pending: Pending) {
    let caller = Caller::Ci {
        ci: ci.fingerprint.to_string(),
        on_behalf: match forward.caller {
            Caller::Key(key) => Some(key),
            _ => None,
        },
    };
    match daemon.route(caller, forward.to, forward.path).await {
        Ok(backend) => {
            if let Ok(caller) = pending.accept().await {
                splice(caller, backend).await;
            }
        }
        Err((reason, message)) => pending.refuse(reason, message).await,
    }
}

/// The upward relay: `path` at the CI `node` names, for the local `caller`,
/// whose user that CI may run as. The exchange opens with [`Via`].
pub async fn relay(
    daemon: &Daemon,
    caller: &Caller,
    node: &str,
    path: &str,
) -> Result<Duplex, Refused> {
    let Caller::Local { uid } = caller else {
        return Err((
            Refusal::Denied,
            "only this host's processes relay".to_owned(),
        ));
    };
    let Some(ci) = daemon.shared.config.ci(node) else {
        return Err((
            Refusal::Unreachable,
            format!("no CI {node} is configured here"),
        ));
    };
    let Some(host) = daemon.user_of_uid(*uid) else {
        return Err((
            Refusal::Denied,
            format!("uid {uid} is no user this host serves"),
        ));
    };
    let user = host.user().name.clone();
    if !ci.users.contains(&user) {
        return Err((Refusal::Denied, format!("the CI may not reach {user} here")));
    }
    let unreachable = |e: String| (Refusal::Unreachable, e);
    let relays = &daemon.shared.relays;
    let key = (ci.fingerprint.to_string(), path.to_owned());
    let existing = relays
        .requesters
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned();
    let requester = match existing {
        Some(requester) => requester,
        None => {
            let requester = daemon.shared.runtime.requester(relays.tls());
            requester
                .connect(&format!("{}{path}", base(&ci.url)))
                .await
                .map_err(|e| unreachable(format!("cannot reach the CI: {e}")))?;
            let requester = Arc::new(requester);
            relays
                .requesters
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, Arc::clone(&requester));
            requester
        }
    };
    let (to, reply) = requester
        .open(TransferMeta::default())
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    let mut duplex = Duplex::requested(to, reply);
    route::write(
        &mut duplex.to,
        &Via {
            major: ROUTE_MAJOR,
            user,
        },
    )
    .await
    .map_err(unreachable)?;
    Ok(duplex)
}

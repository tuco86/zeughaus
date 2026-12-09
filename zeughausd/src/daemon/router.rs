//! The host's router: every exchange opened at its front goes to a user's
//! worker or shim through the exchanges they parked here, to the daemon's
//! own services, or upward to a CI.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use weida::{IncomingRequest, IncomingTransfer, PeerIdentity, Replier};
use zeughaus_link::route::{
    Access, Address, Backend, Caller, Forward, Open, Park, Refusal, Service,
};
use zeughaus_link::worker::WORKER_RESTART_PATH;
use zeughaus_route::{Duplex, PARK_WAIT, Refused, refuse_park};

use super::authorize::authorize;
use super::sessions::UserHost;
use super::{Daemon, upstream};

/// Serves the front on `open` and the parks on `park`.
pub fn serve(daemon: &Arc<Daemon>, open: Replier, park: Replier) {
    let front = Arc::clone(daemon);
    zeughaus_route::front(open, move |peer, open| {
        let daemon = Arc::clone(&front);
        async move { daemon.resolve(peer, open).await }
    });
    let parks = Arc::clone(daemon);
    zeughaus_route::parks(park, move |peer, park, request, from| {
        parks.admit(peer, park, request, from)
    });
}

/// Who a proved peer of the front is.
pub fn caller_of(peer: Option<&PeerIdentity>) -> Option<Caller> {
    match peer? {
        PeerIdentity::Key(fp) => Some(Caller::Key(fp.to_string())),
        PeerIdentity::Local(local) => Some(Caller::Local { uid: local.uid }),
        // A pipe admits the daemon's own user alone, whose uid stands in as
        // 0 there (see `users`).
        PeerIdentity::Windows(_) => Some(Caller::Local { uid: 0 }),
    }
}

impl Daemon {
    /// Where an `Open` from the front goes.
    async fn resolve(
        self: Arc<Self>,
        peer: Option<PeerIdentity>,
        open: Open,
    ) -> Result<Duplex, Refused> {
        let caller = caller_of(peer.as_ref())
            .ok_or_else(|| (Refusal::Denied, "an anonymous caller".to_owned()))?;
        match open.node {
            Some(node) if node != self.shared.fingerprint => {
                upstream::relay(&self, &caller, &node, &open.path).await
            }
            _ => self.route(caller, open.to, open.path).await,
        }
    }

    /// The user an address without one means for `caller`.
    fn default_user(&self, caller: &Caller) -> Option<String> {
        match caller {
            Caller::Local { uid } => self.user_of_uid(*uid).map(|h| h.user().name.clone()),
            Caller::Key(key)
            | Caller::Ci {
                on_behalf: Some(key),
                ..
            } => self.shared.config.only_user(key).map(str::to_owned),
            Caller::Ci {
                on_behalf: None, ..
            } => None,
        }
    }

    /// Routes an exchange to a service of a user of this host: a parked
    /// worker or shim, or the daemon itself.
    pub async fn route(
        self: Arc<Self>,
        caller: Caller,
        to: Address,
        path: String,
    ) -> Result<Duplex, Refused> {
        let user = to
            .user
            .clone()
            .or_else(|| self.default_user(&caller))
            .ok_or_else(|| (Refusal::Unreachable, "no user named".to_owned()))?;
        let host = self.users.get(&user).ok_or_else(|| {
            (
                Refusal::Unreachable,
                format!("this host serves no user {user:?}"),
            )
        })?;
        let access = authorize(
            &self.shared.config,
            &caller,
            &user,
            to.service,
            &path,
            |name| self.users.get(name).map(|h| h.user().uid),
        )
        .ok_or_else(|| (Refusal::Denied, format!("{} of {user} is not yours", path)))?;
        match to.service {
            Service::Daemon => in_process(host, path, access, caller),
            service => {
                let forward = Forward {
                    caller,
                    to: Address {
                        user: Some(user.clone()),
                        service,
                    },
                    access,
                    path,
                };
                self.shared
                    .pool
                    .forward(&(user, service), forward, PARK_WAIT)
                    .await
            }
        }
    }

    /// Takes a park from a process of this host that is who it claims: a
    /// worker of a served user, or the shim of a terminal of its user.
    fn admit(
        &self,
        peer: Option<PeerIdentity>,
        park: Park,
        request: Box<IncomingRequest>,
        from: IncomingTransfer,
    ) {
        let refuse = |request, reason: Refusal, message: String| {
            tokio::spawn(refuse_park(request, reason, message));
        };
        let Some(Caller::Local { uid }) = caller_of(peer.as_ref()) else {
            let message = "only this host's processes park here".to_owned();
            return refuse(request, Refusal::Denied, message);
        };
        let Some(host) = self.user_of_uid(uid) else {
            let message = format!("uid {uid} is no user this host serves");
            return refuse(request, Refusal::Denied, message);
        };
        let name = host.user().name.clone();
        match park.backend {
            Backend::Worker { build } => {
                let key = (name.clone(), Service::Worker);
                self.shared.pool.park(key, request, from, park);
                if build != self.shared.build && self.restart_due(&name) {
                    tokio::spawn(ask_restart(Arc::clone(&self.shared), name, uid));
                }
            }
            Backend::Session(n) if host.knows(n) => {
                self.shared
                    .pool
                    .park((name, Service::Session(n)), request, from, park);
                host.shim_parked(n);
            }
            Backend::Session(n) => refuse(
                request,
                Refusal::Unreachable,
                format!("terminal {n} is no terminal of {name}"),
            ),
            Backend::Host { .. } => refuse(
                request,
                Refusal::Unsupported,
                "hosts park at a CI, not at a host".to_owned(),
            ),
        }
    }
}

/// How long after asking a worker to restart it is not asked again: its
/// other parks of the old build arrive meanwhile.
const RESTART_ASKED: Duration = Duration::from_secs(60);

impl Daemon {
    fn restart_due(&self, user: &str) -> bool {
        let mut asked = self
            .restarts_asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        match asked.get(user) {
            Some(at) if now.duration_since(*at) < RESTART_ASKED => false,
            _ => {
                asked.insert(user.to_owned(), now);
                true
            }
        }
    }
}

/// Asks a user's worker of another build to persist and `exec` itself.
async fn ask_restart(shared: Arc<super::Shared>, user: String, uid: u32) {
    let forward = Forward {
        caller: Caller::Local { uid },
        to: Address {
            user: Some(user.clone()),
            service: Service::Worker,
        },
        access: Access::Control,
        path: WORKER_RESTART_PATH.to_owned(),
    };
    let key = (user.clone(), Service::Worker);
    match shared.pool.forward(&key, forward, PARK_WAIT).await {
        Ok(mut duplex) => {
            let _ = duplex.to.shutdown().await;
            eprintln!("[daemon] asked the worker of {user} to restart into this build");
        }
        Err((reason, message)) => {
            eprintln!("[daemon] cannot ask the worker of {user} to restart: {reason}: {message}");
        }
    }
}

/// The daemon's own services, served in this process over an in-memory
/// stream.
fn in_process(
    host: &Arc<UserHost>,
    path: String,
    access: Access,
    caller: Caller,
) -> Result<Duplex, Refused> {
    if !UserHost::serves(&path) {
        return Err((Refusal::UnknownPath, format!("the daemon serves no {path}")));
    }
    let (near, far) = tokio::io::duplex(64 << 10);
    let (near_from, near_to) = tokio::io::split(near);
    let (far_from, far_to) = tokio::io::split(far);
    let host = Arc::clone(host);
    tokio::spawn(async move {
        host.serve(path, access, caller, Duplex::new(far_to, far_from))
            .await
    });
    Ok(Duplex::new(near_to, near_from))
}

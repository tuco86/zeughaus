//! The CI's router: hosts that cannot be dialled park exchanges here, and
//! editors and the archive reach them through it.
//!
//! - `/route/park`: a host's daemon parks exchanges as `Backend::Host`,
//!   proving the key `[hosts]` pins. They wait in one pool per host alias,
//!   which also keeps what the host announced with its last park (its
//!   addresses, users and build) for the overview.
//! - `/route/open`: an editor opens an exchange to a service of a host,
//!   which `Open.node` names by its fingerprint. The CI forwards it as the
//!   editor's (`Caller::Key`) with control access: the host decides what the
//!   editor may do there.
//! - A host relays its runners' `/enlist` and `/artifacts` exchanges with its
//!   own key, each opened with a `Via` that names the user: the exchange is
//!   the runner's that `ci.toml` names for that host and user
//!   ([`via_runner`]).

use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncRead;
use weida::{Listener, PeerIdentity};
use zeughaus_link::ci::HostView;
use zeughaus_link::route::{
    self, Access, Backend, Caller, Forward, Open, ROUTE_MAJOR, ROUTE_OPEN_PATH, ROUTE_PARK_PATH,
    Refusal, Via,
};
use zeughaus_route::{PARK_WAIT, Pool, Refused, front, parks, refuse_park};

use crate::config::{CiConfig, Shared};
use crate::transport::{editor, principal};

/// The exchanges every host parked, by its alias in `ci.toml`.
pub type Hosts = Pool<String>;

/// How long a host counts as online after its last park while it holds
/// none: the moment between a forward and the park that replaces it.
const ONLINE_AFTER_PARK: Duration = Duration::from_secs(30);

/// The most addresses of a host the overview shows.
const MAX_ADDRESSES: usize = 8;

/// How long a relayed exchange has to say whose it is.
const VIA_TIMEOUT: Duration = Duration::from_secs(30);

/// Serves `/route/park` and `/route/open` on `listener`, with `hosts` as the
/// pools of parked exchanges.
pub fn serve(listener: &Listener, config: Arc<Shared>, hosts: Hosts) -> Result<(), String> {
    let parked = listener
        .replier(ROUTE_PARK_PATH)
        .map_err(|e| format!("no park service: {e}"))?;
    let opened = listener
        .replier(ROUTE_OPEN_PATH)
        .map_err(|e| format!("no route service: {e}"))?;
    {
        let (config, hosts) = (Arc::clone(&config), hosts.clone());
        parks(parked, move |peer, park, request, from| {
            match admit(&config.get(), peer.as_ref(), &park.backend) {
                Ok(alias) => hosts.park(alias, request, from, park),
                Err((reason, message)) => {
                    eprintln!("[route] refused a park: {message}");
                    tokio::spawn(refuse_park(request, reason, message));
                }
            }
        });
    }
    front(opened, move |peer, open| {
        let resolved = resolve(&config.get(), peer.as_ref(), open);
        let hosts = hosts.clone();
        async move {
            let (alias, forward) = resolved?;
            hosts.forward(&alias, forward, PARK_WAIT).await
        }
    });
    Ok(())
}

/// The alias of the host a park comes from: only a host `[hosts]` pins
/// parks here, and only as a host.
fn admit(
    config: &CiConfig,
    peer: Option<&PeerIdentity>,
    backend: &Backend,
) -> Result<String, Refused> {
    let alias = principal(peer)
        .and_then(|principal| config.host_of_fingerprint(&principal).map(str::to_owned))
        .ok_or_else(|| (Refusal::Denied, "this key is no host of ci.toml".to_owned()))?;
    match backend {
        Backend::Host { .. } => Ok(alias),
        Backend::Worker { .. } | Backend::Session(_) => Err((
            Refusal::Unsupported,
            format!("host {alias} parked as something else than a host"),
        )),
    }
}

/// Where an editor's open goes: the alias of the host `Open.node` names, and
/// the forward it gets there.
fn resolve(
    config: &CiConfig,
    peer: Option<&PeerIdentity>,
    open: Open,
) -> Result<(String, Forward), Refused> {
    let caller =
        editor(config, peer).map_err(|why| (Refusal::Denied, format!("this key {why}")))?;
    let alias = open
        .node
        .as_deref()
        .and_then(|node| config.host_of_fingerprint(node))
        .ok_or_else(|| {
            (
                Refusal::Unreachable,
                "no host of this CI has that key".to_owned(),
            )
        })?;
    let forward = Forward {
        caller: Caller::Key(caller),
        to: open.to,
        access: Access::Control,
        path: open.path,
    };
    Ok((alias.to_owned(), forward))
}

/// The runner an exchange a host relays belongs to: `principal` proved the
/// key of a host of `ci.toml`, and the exchange's first frame is the `Via`
/// its daemon wrote, which names the user.
pub async fn via_runner<R>(
    config: &CiConfig,
    principal: Option<&str>,
    body: &mut R,
) -> Result<String, String>
where
    R: AsyncRead + Unpin,
{
    let host = principal
        .filter(|principal| config.is_host_fingerprint(principal))
        .ok_or("the peer is no host of ci.toml")?;
    let via = tokio::time::timeout(VIA_TIMEOUT, route::read::<_, Via>(body))
        .await
        .map_err(|_| "no via".to_owned())??
        .ok_or("the exchange ended before its via")?;
    if via.major != ROUTE_MAJOR {
        return Err(format!("route protocol {} is not {ROUTE_MAJOR}", via.major));
    }
    config
        .runner_of(host, &via.user)
        .map(str::to_owned)
        .ok_or_else(|| format!("user {} of this host is no runner of ci.toml", via.user))
}

/// Every host of `ci.toml`, with what it announced when it last parked.
pub fn host_views(config: &CiConfig, hosts: &Hosts) -> Vec<HostView> {
    let listed = hosts.listed();
    config
        .hosts
        .iter()
        .map(|(alias, host)| {
            let seen = listed.iter().find(|l| &l.key == alias);
            let mut view = HostView {
                alias: alias.clone(),
                fingerprint: host.fingerprint.clone(),
                online: seen.is_some_and(|l| l.parked > 0 || l.at.elapsed() < ONLINE_AFTER_PARK),
                ..HostView::default()
            };
            if let Some(Backend::Host {
                addresses,
                users,
                build,
                ..
            }) = seen.map(|l| &l.park.backend)
            {
                view.addresses = addresses
                    .iter()
                    .filter(|a| a.parse::<std::net::SocketAddr>().is_ok())
                    .take(MAX_ADDRESSES)
                    .cloned()
                    .collect();
                view.users = users.clone();
                view.build = *build;
            }
            view
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use zeughaus_link::route::{Address, Service};

    use super::*;

    const HOST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
    const EDITOR: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000009";

    fn config() -> CiConfig {
        CiConfig::parse(&format!(
            "default_runner = \"a\"\n[hosts.tuco-pc]\nfingerprint = \"{HOST}\"\n\
             [runners.a]\nhost = \"tuco-pc\"\nuser = \"zeughaus\"\n"
        ))
        .unwrap()
    }

    fn peer(fp: &str) -> PeerIdentity {
        PeerIdentity::Key(fp.parse().unwrap())
    }

    fn open(node: Option<&str>) -> Open {
        Open {
            major: ROUTE_MAJOR,
            node: node.map(str::to_owned),
            to: Address {
                user: Some("hannes".to_owned()),
                service: Service::Session(4),
            },
            path: "/kraxn/view".to_owned(),
        }
    }

    #[test]
    fn an_editor_is_forwarded_to_the_host_it_names_as_itself_with_control() {
        let (alias, forward) = resolve(&config(), Some(&peer(EDITOR)), open(Some(HOST))).unwrap();
        assert_eq!(alias, "tuco-pc");
        assert_eq!(
            forward,
            Forward {
                caller: Caller::Key(EDITOR.to_owned()),
                to: open(None).to,
                access: Access::Control,
                path: "/kraxn/view".to_owned(),
            }
        );
    }

    #[test]
    fn an_open_to_no_known_host_or_from_a_host_is_refused() {
        let config = config();
        let refusal =
            |peer: Option<&PeerIdentity>, node| resolve(&config, peer, open(node)).unwrap_err().0;
        assert_eq!(refusal(Some(&peer(EDITOR)), None), Refusal::Unreachable);
        assert_eq!(
            refusal(Some(&peer(EDITOR)), Some(EDITOR)),
            Refusal::Unreachable
        );
        assert_eq!(refusal(Some(&peer(HOST)), Some(HOST)), Refusal::Denied);
        assert_eq!(refusal(None, Some(HOST)), Refusal::Denied);
    }

    #[test]
    fn only_a_configured_host_parks_and_only_as_a_host() {
        let config = config();
        let host = Backend::Host {
            alias: "elsewhere".to_owned(),
            addresses: Vec::new(),
            users: Vec::new(),
            build: 0,
        };
        // The pool key is the alias of ci.toml, whatever the host calls itself.
        assert_eq!(admit(&config, Some(&peer(HOST)), &host).unwrap(), "tuco-pc");
        assert_eq!(
            admit(&config, Some(&peer(EDITOR)), &host).unwrap_err().0,
            Refusal::Denied
        );
        assert_eq!(
            admit(&config, Some(&peer(HOST)), &Backend::Worker { build: 1 })
                .unwrap_err()
                .0,
            Refusal::Unsupported
        );
    }

    async fn via(config: &CiConfig, principal: Option<&str>, via: &Via) -> Result<String, String> {
        let mut bytes = Vec::new();
        route::write(&mut bytes, via).await.unwrap();
        via_runner(config, principal, &mut bytes.as_slice()).await
    }

    #[tokio::test]
    async fn a_relayed_exchange_is_the_runner_of_its_host_and_user() {
        let config = config();
        let user = |user: &str| Via {
            major: ROUTE_MAJOR,
            user: user.to_owned(),
        };
        assert_eq!(
            via(&config, Some(HOST), &user("zeughaus")).await.unwrap(),
            "a"
        );
        assert!(via(&config, Some(HOST), &user("hannes")).await.is_err());
        assert!(via(&config, Some(EDITOR), &user("zeughaus")).await.is_err());
        assert!(via(&config, None, &user("zeughaus")).await.is_err());
        let other = Via {
            major: ROUTE_MAJOR + 1,
            user: "zeughaus".to_owned(),
        };
        assert!(via(&config, Some(HOST), &other).await.is_err());
        let mut empty: &[u8] = &[];
        assert!(via_runner(&config, Some(HOST), &mut empty).await.is_err());
    }

    #[test]
    fn a_host_that_never_parked_is_listed_offline() {
        let hosts = Hosts::new();
        assert_eq!(
            host_views(&config(), &hosts),
            [HostView {
                alias: "tuco-pc".to_owned(),
                fingerprint: HOST.to_owned(),
                ..HostView::default()
            }]
        );
    }
}

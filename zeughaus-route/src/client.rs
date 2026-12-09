//! The route an editor or a command-line client takes to a host's daemon.
//!
//! In this order: the host's own socket when it is this machine
//! (`local.json`), a direct dial to one of its addresses or configured URLs
//! (the first that connects within [`PROBE_WAIT`] wins), else through the
//! first CI it is parked at. While a host is reached through a CI, the
//! direct candidates are probed again every [`REPROBE`], and new exchanges
//! take the direct route once one connects.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use weida::{ClientTls, Requester, Runtime};
use zeughaus_link::route::{Address, Open, ROUTE_MAJOR, ROUTE_OPEN_PATH, Refusal};

use crate::{Duplex, OpenDial, Refused};

/// How long a direct candidate may take to connect.
pub const PROBE_WAIT: Duration = Duration::from_secs(1);
/// How often a host reached through a CI is probed directly again.
pub const REPROBE: Duration = Duration::from_secs(60);

/// What a host's daemon writes to `<state-dir>/local.json` for the clients
/// on its machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalInfo {
    pub fingerprint: String,
    pub alias: String,
    /// `weida+unix://<percent-encoded path>/` (a pipe URL on Windows).
    pub socket: String,
}

/// A host as a CI's overview lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEntry {
    pub fingerprint: String,
    pub alias: String,
    /// The `ip:port` pairs it announced, dialled directly.
    pub addresses: Vec<String>,
    /// The CIs it is parked at, by URL.
    pub ci: Vec<String>,
}

/// How a host is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Its socket on this machine, as a URL base.
    Local(String),
    /// A direct dial, as a URL base.
    Direct(String),
    /// Through a CI: the CI's URL base, and the host's fingerprint there.
    Ci { url: String, host: String },
}

impl Route {
    /// One line: `local <socket>`, `direct <address>` or `ci <url>`.
    pub fn describe(&self) -> String {
        match self {
            Route::Local(socket) => format!("local {socket}"),
            Route::Direct(url) => format!("direct {}", authority(url).unwrap_or(url)),
            Route::Ci { url, .. } => format!("ci {url}"),
        }
    }
}

/// The fingerprint a pinned `weida://sha256:<fp>@host:port/` URL names.
pub fn url_fingerprint(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let (fp, _) = rest.split_once('@')?;
    fp.starts_with("sha256:").then_some(fp)
}

/// The `host:port` of a pinned URL.
fn authority(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
    Some(rest.split('/').next().unwrap_or(rest))
}

/// A URL without its path: what an endpoint path is appended to.
pub fn base(url: &str) -> &str {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.trim_end_matches('/');
    };
    match rest.find('/') {
        Some(at) => &url[..scheme.len() + 3 + at],
        None => url,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The route in use to a host, with its connected requester.
struct Chosen {
    route: Route,
    requester: Arc<Requester>,
    probed: Instant,
}

/// Where hosts are, and the route in use to each.
pub struct Routes {
    runtime: Runtime,
    tls: ClientTls,
    local: Option<LocalInfo>,
    /// Direct daemon URLs from the configuration.
    remotes: Vec<String>,
    hosts: Mutex<BTreeMap<String, HostEntry>>,
    chosen: tokio::sync::Mutex<BTreeMap<String, Chosen>>,
}

impl Routes {
    pub fn new(
        runtime: Runtime,
        tls: ClientTls,
        local: Option<LocalInfo>,
        remotes: Vec<String>,
    ) -> Arc<Routes> {
        Arc::new(Routes {
            runtime,
            tls,
            local,
            remotes,
            hosts: Mutex::new(BTreeMap::new()),
            chosen: tokio::sync::Mutex::new(BTreeMap::new()),
        })
    }

    /// The local host, when a daemon runs on this machine.
    pub fn local(&self) -> Option<&LocalInfo> {
        self.local.as_ref()
    }

    /// Replaces what a CI's overview says of the hosts: their aliases,
    /// addresses and the CIs they are parked at.
    pub fn set_hosts(&self, hosts: impl IntoIterator<Item = HostEntry>) {
        let mut known = lock(&self.hosts);
        for host in hosts {
            known.insert(host.fingerprint.clone(), host);
        }
    }

    /// Every host this client knows: its own, those configured directly and
    /// those a CI lists, as `(fingerprint, alias)`.
    pub fn hosts(&self) -> Vec<(String, String)> {
        let mut out: BTreeMap<String, String> = lock(&self.hosts)
            .values()
            .map(|h| (h.fingerprint.clone(), h.alias.clone()))
            .collect();
        for url in &self.remotes {
            if let Some(fp) = url_fingerprint(url) {
                out.entry(fp.to_owned())
                    .or_insert_with(|| authority(url).unwrap_or(url).to_owned());
            }
        }
        if let Some(local) = &self.local {
            out.insert(local.fingerprint.clone(), local.alias.clone());
        }
        out.into_iter().collect()
    }

    /// The fingerprint of the host with this alias or fingerprint.
    pub fn find(&self, host: &str) -> Option<String> {
        self.hosts()
            .into_iter()
            .find(|(fp, alias)| fp == host || alias == host)
            .map(|(fp, _)| fp)
    }

    /// A requester connected to `<base>/route/open`, within `PROBE_WAIT`
    /// when `probe`.
    async fn connect(&self, base: &str, probe: bool) -> Option<Arc<Requester>> {
        let requester = self.runtime.requester(self.tls.clone());
        let url = format!("{}{ROUTE_OPEN_PATH}", base.trim_end_matches('/'));
        let connected = if probe {
            tokio::time::timeout(PROBE_WAIT, requester.connect(&url))
                .await
                .ok()?
        } else {
            requester.connect(&url).await
        };
        connected.ok().map(|()| Arc::new(requester))
    }

    /// The direct candidates of `host`: configured URLs that name its key,
    /// then the addresses it announced.
    fn direct(&self, host: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .remotes
            .iter()
            .filter(|url| url_fingerprint(url) == Some(host))
            .map(|url| base(url).to_owned())
            .collect();
        if let Some(entry) = lock(&self.hosts).get(host) {
            out.extend(
                entry
                    .addresses
                    .iter()
                    .map(|addr| format!("weida://{host}@{addr}")),
            );
        }
        out.dedup();
        out
    }

    async fn first_direct(&self, host: &str) -> Option<Chosen> {
        for candidate in self.direct(host) {
            if let Some(requester) = self.connect(&candidate, true).await {
                return Some(Chosen {
                    route: Route::Direct(candidate),
                    requester,
                    probed: Instant::now(),
                });
            }
        }
        None
    }

    async fn choose(&self, host: &str) -> Option<Chosen> {
        if let Some(local) = self.local.as_ref().filter(|l| l.fingerprint == host) {
            let socket = base(&local.socket).to_owned();
            let requester = self.connect(&socket, false).await?;
            return Some(Chosen {
                route: Route::Local(socket),
                requester,
                probed: Instant::now(),
            });
        }
        if let Some(direct) = self.first_direct(host).await {
            return Some(direct);
        }
        let cis = lock(&self.hosts).get(host).map(|h| h.ci.clone())?;
        for ci in cis {
            let url = base(&ci).to_owned();
            if let Some(requester) = self.connect(&url, true).await {
                return Some(Chosen {
                    route: Route::Ci {
                        url,
                        host: host.to_owned(),
                    },
                    requester,
                    probed: Instant::now(),
                });
            }
        }
        None
    }

    /// The route to `host` and a requester on it: the one in use, a direct
    /// one in place of a CI once one connects, or a new choice.
    async fn chosen(&self, host: &str) -> Option<(Route, Arc<Requester>)> {
        let mut chosen = self.chosen.lock().await;
        if let Some(c) = chosen.get_mut(host) {
            if matches!(c.route, Route::Ci { .. }) && c.probed.elapsed() >= REPROBE {
                c.probed = Instant::now();
                if let Some(direct) = self.first_direct(host).await {
                    *c = direct;
                }
            }
            return Some((c.route.clone(), c.requester.clone()));
        }
        let c = self.choose(host).await?;
        let out = (c.route.clone(), c.requester.clone());
        chosen.insert(host.to_owned(), c);
        Some(out)
    }

    /// The route to `host` this client would take now.
    pub async fn route(&self, host: &str) -> Option<Route> {
        self.chosen(host).await.map(|(route, _)| route)
    }

    fn open_frame(route: &Route, to: Address, path: &str) -> Open {
        Open {
            major: ROUTE_MAJOR,
            node: match route {
                Route::Ci { host, .. } => Some(host.clone()),
                Route::Local(_) | Route::Direct(_) => None,
            },
            to,
            path: path.to_owned(),
        }
    }

    /// A dial that opens routed streams to `path` of `to` on `host`, on the
    /// route in use now.
    pub async fn dial(&self, host: &str, to: Address, path: &str) -> Result<OpenDial, Refused> {
        let (route, requester) = self.chosen(host).await.ok_or_else(|| no_route(host))?;
        Ok(OpenDial {
            requester,
            open: Routes::open_frame(&route, to, path),
        })
    }

    /// Opens one routed stream to `path` of `to` on `host`. A route that
    /// cannot be reached any more is chosen again once.
    pub async fn open(&self, host: &str, to: Address, path: &str) -> Result<Duplex, Refused> {
        for attempt in 0..2 {
            let (route, requester) = self.chosen(host).await.ok_or_else(|| no_route(host))?;
            let open = Routes::open_frame(&route, to.clone(), path);
            match crate::open(&requester, &open).await {
                Err((Refusal::Unreachable, _)) if attempt == 0 => {
                    self.chosen.lock().await.remove(host);
                }
                other => return other,
            }
        }
        Err(no_route(host))
    }
}

fn no_route(host: &str) -> Refused {
    (
        Refusal::Unreachable,
        format!(
            "no route to host {host}: not this machine, no direct address answers, and no CI lists it"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_into_their_parts() {
        let url = "weida://sha256:ab@10.0.0.1:7460/route/open";
        assert_eq!(url_fingerprint(url), Some("sha256:ab"));
        assert_eq!(authority(url), Some("10.0.0.1:7460"));
        assert_eq!(base(url), "weida://sha256:ab@10.0.0.1:7460");
        assert_eq!(
            base("weida+unix://%2Frun%2Fzeughausd%2Fsock/"),
            "weida+unix://%2Frun%2Fzeughausd%2Fsock"
        );
        assert_eq!(url_fingerprint("weida+unix://%2Fx/"), None);
    }

    #[test]
    fn a_route_describes_itself_in_one_line() {
        assert_eq!(
            Route::Direct("weida://sha256:ab@10.77.1.10:7460".into()).describe(),
            "direct 10.77.1.10:7460"
        );
        assert_eq!(
            Route::Ci {
                url: "weida://sha256:cd@10.77.0.2:7450".into(),
                host: "sha256:ab".into()
            }
            .describe(),
            "ci weida://sha256:cd@10.77.0.2:7450"
        );
    }
}

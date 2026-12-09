//! The route this command line takes to a host's daemon, the way an editor
//! on this machine takes it (`zeughaus_route::client::Routes`): the host's
//! own socket when it is this machine (`local.json`), else a direct dial of
//! one of its addresses or of the `remotes = [..]` of `zeughaus.toml`, else
//! through a CI of its `ci = [..]` that the host is parked at.
//!
//! A command names its host with `--host <alias|fingerprint>` and the user
//! there with `--user <name>`. Without `--host` it is this machine's host,
//! and without `--user` the user this process runs as on this machine; on
//! another host no user is named, so the host picks the one its `allow`
//! gives this machine's key.
//!
//! The CIs are asked for their hosts (`CiOverview.hosts`) only when the host
//! is not this machine, or when every host is listed (`hosts`): a command on
//! the own host runs without a CI.
//!
//! `hosts` prints one line per host: `<alias> <fingerprint> <route>`, the
//! route as `local <socket>`, `direct <address>`, `ci <url>`, or `-` for a
//! host no route reaches now.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use weida::{ClientTls, EndpointAddr, Runtime, RuntimeConfig, Trust};
use zeughaus_link::ci::HostView;
use zeughaus_link::route::{Address, Service};
use zeughaus_link::{CiReply, CiRequest, credentials};
use zeughaus_route::client::{HostEntry, LocalInfo, Route, Routes};
use zeughaus_route::{Duplex, OpenDial};

use crate::mcp::client::{Client, Link};

/// How long a route to a host may take to open, a CI route included: the
/// route waits up to 10 s for an answer per hop, and a host whose daemon
/// re-parks after a restart needs a few seconds more.
const OPEN_WAIT: Duration = Duration::from_secs(30);

/// How long `hosts` waits for the route of one host: a local socket has no
/// probe deadline of its own, and a stale one must not hold the list.
const ROUTE_WAIT: Duration = Duration::from_secs(5);

/// The host and user a command names.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Selector {
    pub host: Option<String>,
    pub user: Option<String>,
}

/// A command's arguments: `--host` and `--user`, the value flags it takes
/// besides, and its operands. A flag stands anywhere; everything that is no
/// flag the command knows is an operand, so a text to type may start with a
/// dash.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Args {
    pub on: Selector,
    flags: Vec<(&'static str, String)>,
    pub operands: Vec<String>,
}

impl Args {
    /// Parses `args`; `extra` are the value flags the command takes besides
    /// `--host` and `--user`.
    pub fn parse(args: &[String], extra: &[&'static str]) -> Result<Args, String> {
        let mut parsed = Args::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let flag = match arg.as_str() {
                "--host" => "--host",
                "--user" => "--user",
                other => match extra.iter().find(|flag| **flag == other) {
                    Some(flag) => *flag,
                    None => {
                        parsed.operands.push(arg.clone());
                        continue;
                    }
                },
            };
            let value = rest
                .next()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{flag} needs a value"))?
                .clone();
            let slot = match flag {
                "--host" => &mut parsed.on.host,
                "--user" => &mut parsed.on.user,
                _ => {
                    if parsed.flag(flag).is_some() {
                        return Err(format!("{flag} is given twice"));
                    }
                    parsed.flags.push((flag, value));
                    continue;
                }
            };
            if slot.replace(value).is_some() {
                return Err(format!("{flag} is given twice"));
            }
        }
        Ok(parsed)
    }

    /// The value of a flag of `extra`.
    pub fn flag(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(flag, _)| *flag == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Runs one command on a runtime of its own and prints what it answers
/// (newline included), or its error after `[word]` on stderr.
pub(crate) fn run<F>(word: &str, command: F) -> ExitCode
where
    F: Future<Output = Result<String, String>>,
{
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("[{word}] cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(command) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[{word}] {e}");
            ExitCode::FAILURE
        }
    }
}

/// The part of the editor's `zeughaus.toml` this process reads. Not strict:
/// the file is the editor's, and holds what it needs besides.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Config {
    remotes: Vec<String>,
    ci: Vec<String>,
}

/// What this machine's files name: its daemon, the direct daemon URLs and
/// the CIs.
struct Sources {
    local: Option<LocalInfo>,
    remotes: Vec<String>,
    ci: Vec<String>,
}

/// Where a daemon of this machine writes `local.json`, in the order they
/// are taken: the system daemon's state directory, then the one a user
/// daemon keeps under this user's state directory.
fn local_candidates(state_dir: &Path) -> Vec<PathBuf> {
    let user = state_dir.join("zeughausd").join("local.json");
    #[cfg(unix)]
    return vec![PathBuf::from("/var/lib/zeughausd/local.json"), user];
    #[cfg(not(unix))]
    return vec![user];
}

/// A fingerprint in the one spelling every list of hosts is compared in.
fn fingerprint(text: &str) -> Option<String> {
    text.parse::<weida::Fingerprint>()
        .ok()
        .map(|fp| fp.to_string())
}

/// A `local.json` text, its fingerprint in that spelling.
fn parse_local(text: &str) -> Result<LocalInfo, String> {
    let mut local: LocalInfo = serde_json::from_str(text).map_err(|e| e.to_string())?;
    local.fingerprint = fingerprint(&local.fingerprint)
        .ok_or_else(|| format!("{:?} is no fingerprint", local.fingerprint))?;
    Ok(local)
}

/// This machine's daemon, from the first `local.json` that reads.
fn read_local(state_dir: &Path) -> Option<LocalInfo> {
    for path in local_candidates(state_dir) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("[hosts] {}: {e}", path.display());
                continue;
            }
        };
        match parse_local(&text) {
            Ok(local) => return Some(local),
            Err(e) => eprintln!("[hosts] {}: {e}", path.display()),
        }
    }
    None
}

/// What of `urls` pins a peer, each in the spelling its fingerprint is
/// compared in; the rest is reported and dropped.
fn pinned(urls: Vec<String>) -> Vec<String> {
    urls.into_iter()
        .filter_map(|url| match EndpointAddr::parse(&url) {
            Ok(addr) if addr.peer.is_some() => Some(addr.to_string()),
            Ok(_) => {
                eprintln!("[hosts] skipping {url}: no pinned fingerprint");
                None
            }
            Err(e) => {
                eprintln!("[hosts] skipping {url}: {e}");
                None
            }
        })
        .collect()
}

fn read_sources(state_dir: &Path) -> Result<Sources, String> {
    let path = state_dir.join("zeughaus.toml");
    let config = match std::fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str::<Config>(&text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    Ok(Sources {
        local: read_local(state_dir),
        remotes: pinned(config.remotes),
        ci: pinned(config.ci),
    })
}

/// The hosts the CIs list, each with the CIs it is online at; `per_ci` is
/// each CI's URL with its overview's hosts. The first CI wins an alias and
/// addresses two list; a host whose fingerprint is none is left out.
pub(crate) fn directory(per_ci: &[(String, Vec<HostView>)]) -> Vec<HostEntry> {
    let mut out: Vec<HostEntry> = Vec::new();
    for (ci, hosts) in per_ci {
        for host in hosts {
            let Some(fp) = fingerprint(&host.fingerprint) else {
                continue;
            };
            let at = match out.iter().position(|known| known.fingerprint == fp) {
                Some(at) => at,
                None => {
                    out.push(HostEntry {
                        fingerprint: fp,
                        alias: host.alias.clone(),
                        addresses: host.addresses.clone(),
                        ci: Vec::new(),
                    });
                    out.len() - 1
                }
            };
            if host.online {
                out[at].ci.push(ci.clone());
            }
        }
    }
    out
}

/// The hosts one CI lists; `None` with a line on stderr when it does not
/// answer, so one CI that is down does not hide the others.
async fn listed_by(url: &str, state_dir: &Path) -> Option<Vec<HostView>> {
    let identity = match credentials::client_identity(state_dir) {
        Ok(identity) => identity,
        Err(e) => {
            eprintln!("[hosts] CI {url}: no client identity: {e}");
            return None;
        }
    };
    let client = Client::new(Ok(Link::new(url.to_owned(), identity)));
    let answer = client.ci(CiRequest::Overview).await;
    client.shutdown().await;
    match answer {
        Ok(CiReply::Overview { overview }) => Some(overview.hosts),
        Ok(other) => {
            eprintln!("[hosts] CI {url}: {}", crate::mcp::unexpected(&other));
            None
        }
        Err(e) => {
            eprintln!("[hosts] CI {url}: {e}");
            None
        }
    }
}

/// The user this process runs as, as the host's daemon names it.
fn own_user() -> Option<String> {
    ["USER", "USERNAME", "LOGNAME"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|user| !user.is_empty() && !user.contains('/'))
}

/// The routes to every host this machine knows, on a weida runtime of
/// their own.
pub(crate) struct Hosts {
    runtime: Runtime,
    routes: Arc<Routes>,
}

/// A host by fingerprint and the user named there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reached {
    pub host: String,
    pub user: Option<String>,
}

impl Hosts {
    /// The routes of `state_dir`'s files, with the hosts its CIs list when
    /// `ask_cis`.
    async fn load(state_dir: &Path, sources: Sources, ask_cis: bool) -> Result<Hosts, String> {
        // The local socket needs no identity; a direct or CI route without
        // one is refused in the handshake, which names the reason.
        let tls = match credentials::client_identity(state_dir) {
            Ok(identity) => ClientTls::new(Trust::by_address()).with_identity(identity),
            Err(e) => {
                if ask_cis || sources.local.is_none() {
                    eprintln!(
                        "[hosts] no client identity: {e}: only this machine's daemon \
                         lets this process in"
                    );
                }
                ClientTls::new(Trust::by_address())
            }
        };
        let runtime = Runtime::new(RuntimeConfig::default()).map_err(|e| format!("weida: {e}"))?;
        let routes = Routes::new(runtime.clone(), tls, sources.local, sources.remotes);
        if ask_cis {
            let mut per_ci = Vec::with_capacity(sources.ci.len());
            for url in sources.ci {
                if let Some(hosts) = listed_by(&url, state_dir).await {
                    per_ci.push((url, hosts));
                }
            }
            routes.set_hosts(directory(&per_ci));
        }
        Ok(Hosts { runtime, routes })
    }

    /// Every host, with what each CI lists.
    pub async fn all(state_dir: &Path) -> Result<Hosts, String> {
        let sources = read_sources(state_dir)?;
        Hosts::load(state_dir, sources, true).await
    }

    /// The routes, and the host and user `on` names. The CIs are asked only
    /// for a host that is not this machine.
    pub async fn reach(state_dir: &Path, on: &Selector) -> Result<(Hosts, Reached), String> {
        let sources = read_sources(state_dir)?;
        let local = sources.local.clone();
        let is_local = |name: &str| {
            local.as_ref().is_some_and(|local| {
                local.alias == name || Some(&local.fingerprint) == fingerprint(name).as_ref()
            })
        };
        let host = match (&on.host, &local) {
            (None, Some(local)) => local.fingerprint.clone(),
            (None, None) => {
                return Err(
                    "no daemon runs on this machine (no local.json): name a host with --host"
                        .to_owned(),
                );
            }
            (Some(name), Some(local)) if is_local(name) => local.fingerprint.clone(),
            (Some(name), _) => {
                let hosts = Hosts::load(state_dir, sources, true).await?;
                let host = hosts.routes.find(name).ok_or_else(|| {
                    format!(
                        "no host {name}: not this machine, no remote of zeughaus.toml and \
                         no CI lists it"
                    )
                })?;
                let user = on.user.clone();
                return Ok((hosts, Reached { host, user }));
            }
        };
        let hosts = Hosts::load(state_dir, sources, false).await?;
        let user = on.user.clone().or_else(own_user);
        Ok((hosts, Reached { host, user }))
    }

    /// The runtime the routes dial on, for a kraxn view.
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    fn address(reached: &Reached, service: Service) -> Address {
        Address {
            user: reached.user.clone(),
            service,
        }
    }

    /// Opens one routed stream to `path` of `service` on the reached host.
    pub async fn open(
        &self,
        reached: &Reached,
        service: Service,
        path: &str,
    ) -> Result<Duplex, String> {
        let address = Hosts::address(reached, service);
        tokio::time::timeout(OPEN_WAIT, self.routes.open(&reached.host, address, path))
            .await
            .map_err(|_| format!("{path}: no route opened within {} s", OPEN_WAIT.as_secs()))?
            .map_err(|(reason, message)| format!("{path}: {reason}: {message}"))
    }

    /// A dial that opens such streams, for a kraxn view.
    pub async fn dial(
        &self,
        reached: &Reached,
        service: Service,
        path: &str,
    ) -> Result<OpenDial, String> {
        let address = Hosts::address(reached, service);
        tokio::time::timeout(OPEN_WAIT, self.routes.dial(&reached.host, address, path))
            .await
            .map_err(|_| format!("{path}: no route within {} s", OPEN_WAIT.as_secs()))?
            .map_err(|(reason, message)| format!("{path}: {reason}: {message}"))
    }

    /// One request and its reply on an exchange of its own: the request half
    /// ends once written, which is what lets the peer answer; a reply longer
    /// than `cap` bytes is refused.
    pub async fn one_shot(
        &self,
        reached: &Reached,
        service: Service,
        path: &str,
        request: &[u8],
        cap: usize,
    ) -> Result<Vec<u8>, String> {
        let Duplex { mut to, mut from } = self.open(reached, service, path).await?;
        let sent = async {
            to.write_all(request).await?;
            to.shutdown().await
        };
        sent.await.map_err(|e| format!("{path}: {e}"))?;
        let mut body = Vec::new();
        (&mut from)
            .take(cap as u64 + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        if body.len() > cap {
            return Err(format!("{path}: the reply is longer than {cap} bytes"));
        }
        Ok(body)
    }

    /// Closes every connection cleanly, so what was written reaches the
    /// peer before the process exits.
    pub async fn shutdown(self) {
        drop(self.routes);
        self.runtime.shutdown().await;
    }
}

/// One line of `hosts`.
pub(crate) fn host_line(alias: &str, fingerprint: &str, route: Option<&Route>) -> String {
    let route = route.map_or_else(|| "-".to_owned(), Route::describe);
    format!("{alias} {fingerprint} {route}\n")
}

/// `hosts`: every host this machine knows and the route to it now.
pub fn list(args: &[String], state_dir: &Path) -> ExitCode {
    if !args.is_empty() {
        eprintln!("[hosts] hosts takes nothing\n{}", crate::USAGE);
        return ExitCode::FAILURE;
    }
    run("hosts", async {
        let hosts = Hosts::all(state_dir).await?;
        let mut text = String::new();
        for (fp, alias) in hosts.routes.hosts() {
            let route = tokio::time::timeout(ROUTE_WAIT, hosts.routes.route(&fp))
                .await
                .ok()
                .flatten();
            text.push_str(&host_line(&alias, &fp, route.as_ref()));
        }
        hosts.shutdown().await;
        Ok(text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn fp(byte: &str) -> String {
        format!("sha256:{}", byte.repeat(32))
    }

    #[test]
    fn host_and_user_stand_anywhere_and_the_rest_are_operands() {
        let parsed = Args::parse(
            &args(&[
                "3", "--host", "work-a", "-la", "--user", "runner", "--rows", "5",
            ]),
            &["--rows"],
        )
        .unwrap();
        assert_eq!(
            parsed.on,
            Selector {
                host: Some("work-a".into()),
                user: Some("runner".into()),
            }
        );
        assert_eq!(parsed.operands, args(&["3", "-la"]));
        assert_eq!(parsed.flag("--rows"), Some("5"));

        // A flag the command does not take is an operand.
        let plain = Args::parse(&args(&["--rows", "5"]), &[]).unwrap();
        assert_eq!(plain.operands, args(&["--rows", "5"]));

        assert!(Args::parse(&args(&["--host"]), &[]).is_err());
        assert!(Args::parse(&args(&["--host", ""]), &[]).is_err());
        assert!(Args::parse(&args(&["--user", "a", "--user", "b"]), &[]).is_err());
        assert!(Args::parse(&args(&["--rows", "1", "--rows", "2"]), &["--rows"]).is_err());
    }

    #[test]
    fn a_host_is_online_at_the_cis_that_say_so() {
        let a = fp("ab");
        let view = |alias: &str, online: bool| HostView {
            alias: alias.into(),
            fingerprint: a.clone(),
            addresses: vec![format!("10.0.0.{}:7460", alias.len())],
            users: vec!["hannes".into()],
            online,
            build: 1,
        };
        let broken = HostView {
            fingerprint: "nope".into(),
            ..view("broken", true)
        };
        let hosts = directory(&[
            ("weida://ci-1/".into(), vec![view("home", false), broken]),
            ("weida://ci-2/".into(), vec![view("other-name", true)]),
        ]);
        assert_eq!(
            hosts,
            vec![HostEntry {
                fingerprint: a,
                alias: "home".into(),
                addresses: vec!["10.0.0.4:7460".into()],
                ci: vec!["weida://ci-2/".into()],
            }]
        );
    }

    #[test]
    fn local_json_is_refused_without_a_fingerprint() {
        let a = fp("ab");
        let text = format!(
            r#"{{"fingerprint":"{a}","alias":"tuco-pc","socket":"weida+unix://%2Frun%2Fzeughausd%2Fsock/"}}"#
        );
        let local = parse_local(&text).unwrap();
        assert_eq!(local.fingerprint, a);
        assert_eq!(local.alias, "tuco-pc");
        assert!(parse_local(r#"{"fingerprint":"x","alias":"a","socket":"s"}"#).is_err());
    }

    #[test]
    fn a_host_line_names_its_route_or_none() {
        let a = fp("ab");
        assert_eq!(
            host_line(
                "home-a",
                &a,
                Some(&Route::Direct(format!("weida://{a}@10.77.1.10:7460")))
            ),
            format!("home-a {a} direct 10.77.1.10:7460\n")
        );
        assert_eq!(
            host_line(
                "work-a",
                &a,
                Some(&Route::Ci {
                    url: "weida://x@10.77.0.2:7450".into(),
                    host: a.clone(),
                })
            ),
            format!("work-a {a} ci weida://x@10.77.0.2:7450\n")
        );
        assert_eq!(host_line("gone", &a, None), format!("gone {a} -\n"));
    }
}

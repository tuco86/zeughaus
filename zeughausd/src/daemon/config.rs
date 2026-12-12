//! `zeughausd.toml`: who this host is, where it listens, which CIs it parks
//! at and which client keys reach which of its users.
//!
//! ```toml
//! alias = "tuco-pc"                       # default: the hostname
//! listen = ["0.0.0.0:7460"]               # optional QUIC listener for direct dials
//! announce = ["10.0.0.10:7460"]           # addresses the CI tells editors
//! [[ci]]
//! url = "weida://sha256:<fp>@ci.example:7450/"
//! users = ["zeughaus", "hannes"]          # users the CI may run jobs and sessions as, and copy logs of
//! [[allow]]
//! key = "sha256:<editor fp>"
//! user = "hannes"
//! access = "control"                      # "control" or "view"
//! ```
//!
//! Every user named must exist. A daemon that runs as neither root nor the
//! Windows service (and every daemon on macOS) serves its own user only, so
//! only that user may be named.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;

use serde::Deserialize;
use weida::Fingerprint;
use zeughaus_link::route::Access;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    listen: Vec<String>,
    #[serde(default)]
    announce: Vec<String>,
    #[serde(default)]
    ci: Vec<CiFile>,
    #[serde(default)]
    allow: Vec<AllowFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct CiFile {
    url: String,
    #[serde(default)]
    users: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowFile {
    key: String,
    user: String,
    access: String,
}

/// A CI this host parks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ci {
    pub url: String,
    pub fingerprint: Fingerprint,
    /// The users the CI may run jobs and sessions as, and copy the logs of.
    pub users: Vec<String>,
}

/// A client key that reaches a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allow {
    pub key: Fingerprint,
    pub user: String,
    pub access: Access,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub alias: String,
    pub listen: Vec<SocketAddr>,
    pub announce: Vec<String>,
    pub ci: Vec<Ci>,
    pub allow: Vec<Allow>,
}

/// How the daemon runs: as root for every mapped user, or as one user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Root,
    /// The user this daemon runs as.
    User(String),
}

impl Config {
    /// Every user this host serves: those a key reaches and those a CI may
    /// use, in name order.
    pub fn users(&self) -> Vec<String> {
        let users: BTreeSet<&str> = self
            .allow
            .iter()
            .map(|a| a.user.as_str())
            .chain(
                self.ci
                    .iter()
                    .flat_map(|c| c.users.iter().map(String::as_str)),
            )
            .collect();
        users.into_iter().map(str::to_owned).collect()
    }

    /// The CI with this fingerprint.
    pub fn ci(&self, fingerprint: &str) -> Option<&Ci> {
        let fingerprint: Fingerprint = fingerprint.parse().ok()?;
        self.ci.iter().find(|ci| ci.fingerprint == fingerprint)
    }

    /// What `key` may do as `user`.
    pub fn allowed(&self, key: &str, user: &str) -> Option<Access> {
        let key: Fingerprint = key.parse().ok()?;
        self.allow
            .iter()
            .filter(|a| a.key == key && a.user == user)
            .map(|a| a.access)
            .max()
    }

    /// The one user `key` reaches, when it reaches exactly one.
    pub fn only_user(&self, key: &str) -> Option<&str> {
        let key: Fingerprint = key.parse().ok()?;
        let users: BTreeSet<&str> = self
            .allow
            .iter()
            .filter(|a| a.key == key)
            .map(|a| a.user.as_str())
            .collect();
        (users.len() == 1).then(|| *users.iter().next().expect("one user"))
    }
}

/// Reads `path`; a missing file is the empty configuration (the local user
/// alone, through the local socket).
pub fn load(
    path: &Path,
    mode: &Mode,
    user_exists: impl Fn(&str) -> bool,
) -> Result<Config, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    parse(&text, mode, user_exists).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse(
    text: &str,
    mode: &Mode,
    user_exists: impl Fn(&str) -> bool,
) -> Result<Config, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let alias = match file.alias {
        Some(alias) if alias.trim().is_empty() => return Err("alias is empty".to_owned()),
        Some(alias) => alias,
        None => hostname(),
    };
    let listen = file
        .listen
        .iter()
        .map(|addr| {
            addr.parse::<SocketAddr>()
                .map_err(|e| format!("listen {addr:?}: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for addr in &file.announce {
        addr.parse::<SocketAddr>()
            .map_err(|e| format!("announce {addr:?}: {e}"))?;
    }
    let check_user = |user: &str| -> Result<(), String> {
        if !user_exists(user) {
            return Err(format!("no user {user:?} on this host"));
        }
        match mode {
            Mode::User(own) if own != user => Err(format!(
                "this daemon runs as {own:?} and serves no other user, not {user:?}"
            )),
            _ => Ok(()),
        }
    };
    let mut ci = Vec::new();
    for entry in file.ci {
        let fingerprint = zeughaus_route::client::url_fingerprint(&entry.url)
            .ok_or_else(|| format!("ci {:?} names no sha256 fingerprint", entry.url))?
            .parse::<Fingerprint>()
            .map_err(|e| format!("ci {:?}: {e}", entry.url))?;
        for user in &entry.users {
            check_user(user)?;
        }
        ci.push(Ci {
            url: entry.url,
            fingerprint,
            users: entry.users,
        });
    }
    let mut allow = Vec::new();
    for entry in file.allow {
        let key = entry
            .key
            .parse::<Fingerprint>()
            .map_err(|e| format!("allow key {:?}: {e}", entry.key))?;
        check_user(&entry.user)?;
        let access = match entry.access.as_str() {
            "control" => Access::Control,
            "view" => Access::View,
            other => return Err(format!("allow access {other:?} is not control or view")),
        };
        allow.push(Allow {
            key,
            user: entry.user,
            access,
        });
    }
    Ok(Config {
        alias,
        listen,
        announce: file.announce,
        ci,
        allow,
    })
}

/// This machine's name, for an alias nobody configured.
fn hostname() -> String {
    for path in ["/etc/hostname", "/proc/sys/kernel/hostname"] {
        if let Ok(name) = std::fs::read_to_string(path) {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FP_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn users(name: &str) -> bool {
        ["hannes", "zeughaus", "runner"].contains(&name)
    }

    fn full() -> String {
        format!(
            r#"
alias = "home-a"
listen = ["0.0.0.0:7460"]
announce = ["10.77.1.10:7460"]
[[ci]]
url = "weida://{FP_A}@10.77.0.2:7450/"
users = ["zeughaus", "hannes"]
[[allow]]
key = "{FP_B}"
user = "hannes"
access = "control"
"#
        )
    }

    #[test]
    fn a_full_file_names_its_users_cis_and_keys() {
        let config = parse(&full(), &Mode::Root, users).unwrap();
        assert_eq!(config.alias, "home-a");
        assert_eq!(
            config.listen,
            ["0.0.0.0:7460".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(config.users(), ["hannes", "zeughaus"]);
        assert!(config.ci(FP_A).is_some());
        assert_eq!(config.allowed(FP_B, "hannes"), Some(Access::Control));
        assert_eq!(config.allowed(FP_B, "zeughaus"), None);
        assert_eq!(config.only_user(FP_B), Some("hannes"));
    }

    #[test]
    fn an_empty_file_is_the_local_user_alone() {
        let config = parse("", &Mode::User("hannes".into()), users).unwrap();
        assert!(config.users().is_empty() && config.ci.is_empty() && config.allow.is_empty());
        assert!(!config.alias.is_empty());
    }

    #[test]
    fn what_cannot_be_served_is_refused() {
        // An unknown key, a user who does not exist, another user in user
        // mode, a bad access, a key that is no fingerprint, a CI without one.
        assert!(parse("port = 1", &Mode::Root, users).is_err());
        let ghost = full().replace("\"zeughaus\", \"hannes\"", "\"ghost\"");
        assert!(parse(&ghost, &Mode::Root, users).is_err());
        assert!(parse(&full(), &Mode::User("hannes".into()), users).is_err());
        assert!(
            parse(
                &full().replace("\"control\"", "\"root\""),
                &Mode::Root,
                users
            )
            .is_err()
        );
        assert!(parse(&full().replace(FP_B, "sha256:zz"), &Mode::Root, users).is_err());
        assert!(parse(&full().replace(&format!("{FP_A}@"), ""), &Mode::Root, users).is_err());
    }
}

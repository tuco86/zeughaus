//! Where the daemon is reached: its local socket, for the host's own
//! processes and clients, and an optional QUIC listener for direct dials.
//!
//! The local socket is the one place a kernel proves who asks: a root daemon
//! serves `/run/zeughausd/sock` to every user (the directory `0755`, the
//! socket `0666`) and tells them apart by uid; the Windows service serves
//! the pipe its name names (`\\.\pipe\zeughausd`) to every account and
//! tells them apart by SID; a daemon of one user serves `<state-dir>/sock`
//! (on Windows a pipe named for the user and the state directory) to that
//! user alone. `local.json` beside the identity tells clients on the
//! machine the host's fingerprint, alias and socket.
//!
//! The QUIC listener admits only pinned keys: every `allow` key and every
//! configured CI. A bind on a routable address with nobody pinned is
//! refused, as a terminal endpoint must never be served anonymously.

use std::net::SocketAddr;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use weida::{Fingerprint, Identity, Listener, LocalClients, ServerTls, Trust};
use zeughaus_route::client::LocalInfo;

use super::config::Config;

/// The socket every user's processes reach a root daemon at.
#[cfg(unix)]
pub const ROOT_SOCKET: &str = "/run/zeughausd/sock";

/// `weida+unix://<percent-encoded path>/`: every byte but `A-Za-z0-9-._~`
/// percent-encoded, as weida writes it.
#[cfg(unix)]
pub fn unix_url(path: &Path) -> String {
    let mut url = String::from("weida+unix://");
    for b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(b) {
            url.push(char::from(*b));
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url.push('/');
    url
}

/// Binds the local socket: `/run/zeughausd/sock` for every user when
/// `root`, else `<state-dir>/sock` for this user; on Windows the pipe
/// `service` for every account when `root`, else [`user_pipe`]. Returns the
/// binding and its URL base.
pub fn bind_local(
    listener: &Listener,
    state_dir: &Path,
    root: bool,
    user: &str,
    service: &str,
) -> Result<(Box<dyn std::any::Any + Send>, String), String> {
    // A root daemon or service is reached by every user's processes and
    // clients; the kernel says who each one is.
    let clients = if root {
        LocalClients::AllAccounts
    } else {
        LocalClients::Owner
    };
    #[cfg(unix)]
    {
        let _ = (user, service);
        let path = if root {
            let path = PathBuf::from(ROOT_SOCKET);
            let dir = path.parent().expect("the socket has a directory");
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            set_mode(dir, 0o755)?;
            path
        } else {
            state_dir.join("sock")
        };
        let binding = listener
            .bind_unix_with(&path, &clients)
            .map_err(|e| format!("cannot bind {}: {e}", path.display()))?;
        Ok((Box::new(binding), unix_url(&path)))
    }
    #[cfg(windows)]
    {
        let name = if root {
            service.to_owned()
        } else {
            user_pipe(user, state_dir)
        };
        let binding = listener
            .bind_pipe_with(&name, &clients)
            .map_err(|e| format!("cannot bind the pipe {name}: {e}"))?;
        Ok((Box::new(binding), format!("weida+pipe://{name}/")))
    }
}

/// The pipe of a daemon that serves `user` alone from `state_dir`:
/// `zeughausd-<user>-<hash of the state directory>`, so two daemons of one
/// user on two state directories each have their own, as their sockets
/// would on unix.
#[cfg(any(windows, test))]
pub fn user_pipe(user: &str, state_dir: &Path) -> String {
    let dir = std::path::absolute(state_dir).unwrap_or_else(|_| state_dir.to_owned());
    // FNV-1a: a name, not a secret; the pipe's DACL admits the user alone.
    let hash = dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("zeughausd-{user}-{hash:016x}")
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {mode:o} {}: {e}", path.display()))
}

/// The keys the QUIC listener admits: every `allow` key, every CI.
pub fn trust(config: &Config) -> Trust {
    let mut keys: Vec<Fingerprint> = config
        .allow
        .iter()
        .map(|a| a.key)
        .chain(config.ci.iter().map(|c| c.fingerprint))
        .collect();
    // A `Trust` is part of weida's pool key: the same configuration must
    // build the same value.
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .fold(Trust::by_address(), |trust, key| trust.and_pin(key))
}

/// Binds one QUIC listener per `listen` address under `identity`.
pub async fn bind_quic(
    listener: &Listener,
    config: &Config,
    identity: &Identity,
) -> Result<Vec<Box<dyn std::any::Any + Send>>, String> {
    let trust = trust(config);
    let mut out: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
    for &addr in &config.listen {
        refuse_anonymous_exposure(addr, &trust)?;
        let binding = listener
            .bind_quic(
                addr,
                ServerTls::new(identity.clone()).require_client(trust.clone()),
            )
            .await
            .map_err(|e| format!("cannot bind {addr}: {e}"))?;
        eprintln!("[daemon] listening on {}", binding.local_addr());
        out.push(Box::new(binding));
    }
    Ok(out)
}

/// Refuses a reachable bind that would accept anybody.
fn refuse_anonymous_exposure(bind: SocketAddr, trust: &Trust) -> Result<(), String> {
    if trust.is_empty() && !bind.ip().is_loopback() {
        return Err(format!(
            "refusing to serve {bind}: no client key and no CI is configured, and a \
             non-loopback address must not be served anonymously"
        ));
    }
    Ok(())
}

/// Writes `<state-dir>/local.json` atomically, readable by every user.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn write_local(state_dir: &Path, info: &LocalInfo, root: bool) -> Result<(), String> {
    let path = state_dir.join("local.json");
    let json = serde_json::to_vec_pretty(info).map_err(|e| e.to_string())?;
    let tmp = state_dir.join(format!("local.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
    #[cfg(unix)]
    set_mode(&tmp, 0o644)?;
    // The service's directory admits nobody else; this file every account.
    #[cfg(windows)]
    if root {
        super::win::set_dacl(&tmp, super::win::LOCAL_JSON_SDDL)
            .map_err(|e| format!("cannot open {} to every user: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_socket_path_becomes_a_percent_encoded_url() {
        assert_eq!(
            unix_url(Path::new("/run/zeughausd/sock")),
            "weida+unix://%2Frun%2Fzeughausd%2Fsock/"
        );
    }

    #[test]
    fn a_users_pipe_is_named_for_the_user_and_the_state_directory() {
        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let pipe = user_pipe("hannes", &root.join("zh-a"));
        assert!(pipe.starts_with("zeughausd-hannes-"), "{pipe}");
        assert_eq!(pipe, user_pipe("hannes", &root.join("zh-a")));
        assert_ne!(pipe, user_pipe("hannes", &root.join("zh-b")));
    }
}

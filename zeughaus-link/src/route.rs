//! Routed exchanges: how a stream reaches a process that cannot be dialled.
//!
//! Every routed exchange is one weida Req/Rep stream per hop; the stream is
//! the correlation, so no frame carries an id, and a cancel or backpressure
//! on one hop carries through to the next.
//!
//! - [`ROUTE_OPEN_PATH`] is the front. A caller opens an exchange and writes
//!   an [`Open`] frame. The node answers with an [`Answer`] frame; both
//!   directions then carry raw bytes.
//! - [`ROUTE_PARK_PATH`] is where backends park. A backend opens an exchange,
//!   writes a [`Park`] frame and waits. The router's reply to it begins with
//!   a [`Parked`] frame: the [`Forward`] that uses it, or why the park was
//!   refused. After a forward the backend writes an [`Answer`] frame on its
//!   request half. After that the request half carries backend-to-caller
//!   bytes and the reply carries caller-to-backend bytes.
//!
//! Nodes: the CI routes to hosts by host fingerprint, and hosts park at the
//! CI. A host's daemon routes to its shims and workers by `(user, service)`,
//! and they park at its local socket. [`Via`] opens a host's upward relay to
//! the CI on behalf of one of its users.
//!
//! Frames are those of [`crate::frame`], bounded by
//! [`MAX_ROUTE_FRAME_BYTES`]. Enums travel by variant index: variants are
//! only appended.

use serde::{Deserialize, Serialize};

/// The front of a node: callers open routed exchanges here.
pub const ROUTE_OPEN_PATH: &str = "/route/open";
/// Where backends park exchanges for the node to forward.
pub const ROUTE_PARK_PATH: &str = "/route/park";
/// The protocol major both ends of a hop must share.
pub const ROUTE_MAJOR: u32 = 1;
/// The most one routing frame body carries.
pub const MAX_ROUTE_FRAME_BYTES: usize = 64 << 10;

/// What a caller asks a node for: a path of a service of a user, on this
/// node or the one `node` names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    pub major: u32,
    /// A node fingerprint: `None` (or the node's own) is this node; a host's
    /// fingerprint at the CI forwards to that host; a CI's fingerprint at a
    /// host's daemon is the upward relay.
    pub node: Option<String>,
    pub to: Address,
    pub path: String,
}

/// A service of a user on a node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Address {
    /// `None` is the node itself, or the caller's own user where the node
    /// knows it.
    pub user: Option<String>,
    pub service: Service,
}

/// Which process of a user serves an exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Service {
    /// The host's daemon itself: workspaces, activity, the local API.
    Daemon,
    /// The user's worker: graphs, runs, the CI executor.
    Worker,
    /// The shim of terminal `n`.
    Session(u64),
}

/// The first frame a backend writes on a parked exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Park {
    pub major: u32,
    pub backend: Backend,
}

/// Who parks an exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    /// A host's daemon parking at a CI: its alias, the addresses it is
    /// dialled at, the users the CI may reach and its build.
    Host {
        alias: String,
        addresses: Vec<String>,
        users: Vec<String>,
        build: u64,
    },
    /// A user's worker parking at its host's daemon, with its build: a
    /// daemon of another build asks it to restart.
    Worker { build: u64 },
    /// The shim of terminal `n` parking at its host's daemon.
    Session(u64),
}

/// The router's first frame on the reply of a parked exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Parked {
    /// A caller uses the exchange.
    Forward(Forward),
    /// The park was not taken.
    Refused { reason: Refusal, message: String },
}

/// What the router hands a parked exchange: who asked, for what, with which
/// access the router decided, on which path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub caller: Caller,
    pub to: Address,
    pub access: Access,
    pub path: String,
}

/// Who opened an exchange, as the node that forwards it knows them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Caller {
    /// A peer's client key, by fingerprint.
    Key(String),
    /// A process of the host, by the served user its kernel-proven uid or
    /// account SID resolved to at the daemon's front.
    Local { user: String },
    /// A CI, by fingerprint, for the client key it forwards, or for itself.
    Ci {
        ci: String,
        on_behalf: Option<String>,
    },
}

/// What a caller may do on an exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Access {
    View,
    Control,
}

/// A node's or backend's answer to an exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Accepted,
    Refused { reason: Refusal, message: String },
}

/// Why an exchange was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    /// Nothing serves that address now.
    Unreachable,
    /// The caller may not.
    Denied,
    /// The backend serves no such path.
    UnknownPath,
    /// Too many exchanges parked or open.
    Busy,
    /// Another protocol major, or a request this node does not serve.
    Unsupported,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Unreachable => "unreachable",
            Refusal::Denied => "denied",
            Refusal::UnknownPath => "unknown path",
            Refusal::Busy => "busy",
            Refusal::Unsupported => "unsupported",
        })
    }
}

/// The first frame of an exchange a host's daemon relays upward to a CI for
/// one of its users: the CI takes the exchange as that user's runner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Via {
    pub major: u32,
    pub user: String,
}

/// Writes one routing frame.
#[cfg(feature = "tokio")]
pub async fn write<W, T>(w: &mut W, msg: &T) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    crate::frame::write_frame_max(w, msg, MAX_ROUTE_FRAME_BYTES).await
}

/// Reads one routing frame; `None` at a clean end.
#[cfg(feature = "tokio")]
pub async fn read<R, T>(r: &mut R) -> Result<Option<T>, String>
where
    R: tokio::io::AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    crate::frame::read_frame_max(r, MAX_ROUTE_FRAME_BYTES).await
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::*;

    async fn round_trip<T>(msg: T)
    where
        T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let mut buf = Vec::new();
        write(&mut buf, &msg).await.unwrap();
        let mut r: &[u8] = &buf;
        assert_eq!(read::<_, T>(&mut r).await.unwrap(), Some(msg));
        assert_eq!(read::<_, T>(&mut r).await.unwrap(), None::<T>);
    }

    #[tokio::test]
    async fn every_frame_round_trips() {
        let to = Address {
            user: Some("hannes".into()),
            service: Service::Session(7),
        };
        round_trip(Open {
            major: ROUTE_MAJOR,
            node: Some("sha256:ab".into()),
            to: to.clone(),
            path: "/kraxn/view".into(),
        })
        .await;
        for backend in [
            Backend::Host {
                alias: "tuco-pc".into(),
                addresses: vec!["10.0.0.10:7460".into()],
                users: vec!["zeughaus".into(), "hannes".into()],
                build: 412,
            },
            Backend::Worker { build: 412 },
            Backend::Session(3),
        ] {
            round_trip(Park {
                major: ROUTE_MAJOR,
                backend,
            })
            .await;
        }
        for caller in [
            Caller::Key("sha256:01".into()),
            Caller::Local {
                user: "hannes".into(),
            },
            Caller::Ci {
                ci: "sha256:02".into(),
                on_behalf: Some("sha256:03".into()),
            },
            Caller::Ci {
                ci: "sha256:02".into(),
                on_behalf: None,
            },
        ] {
            let forward = Forward {
                caller,
                to: to.clone(),
                access: Access::View,
                path: "/kraxn/replicate".into(),
            };
            round_trip(forward.clone()).await;
            round_trip(Parked::Forward(forward)).await;
        }
        round_trip(Answer::Accepted).await;
        round_trip(Parked::Refused {
            reason: Refusal::Busy,
            message: "16 parked".into(),
        })
        .await;
        for reason in [
            Refusal::Unreachable,
            Refusal::Denied,
            Refusal::UnknownPath,
            Refusal::Busy,
            Refusal::Unsupported,
        ] {
            round_trip(Answer::Refused {
                reason,
                message: "no".into(),
            })
            .await;
        }
        round_trip(Via {
            major: ROUTE_MAJOR,
            user: "zeughaus".into(),
        })
        .await;
    }

    #[tokio::test]
    async fn a_frame_over_the_bound_is_refused() {
        let open = Open {
            major: ROUTE_MAJOR,
            node: None,
            to: Address {
                user: None,
                service: Service::Daemon,
            },
            path: "/".repeat(MAX_ROUTE_FRAME_BYTES),
        };
        let mut buf = Vec::new();
        assert!(write(&mut buf, &open).await.is_err());
        let len = (MAX_ROUTE_FRAME_BYTES as u32 + 1).to_le_bytes();
        let mut r: &[u8] = &len;
        let err = read::<_, Open>(&mut r).await.unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }
}

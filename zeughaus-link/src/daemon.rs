//! The local API between a host's daemon and the processes it starts: the
//! user's worker and every terminal's shim.
//!
//! Its paths are on [`Service::Daemon`](crate::route::Service::Daemon) and
//! reachable only from the host's own processes, each for its own user. A
//! request is one routed exchange: the request frame, then a reply frame of
//! `Result<_, String>`. Frames are those of [`crate::frame`], bounded by
//! [`MAX_DAEMON_FRAME_BYTES`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::activity::ActivityKind;

/// Starts a terminal: [`SpawnRequest`] in, [`SpawnReply`] out.
pub const DAEMON_SPAWN_PATH: &str = "/daemon/spawn";
/// Waits for a terminal's log to end: [`WaitRequest`] in, [`RunExit`] out.
pub const DAEMON_WAIT_PATH: &str = "/daemon/wait";
/// Closes a terminal: [`CloseRequest`] in, `()` out.
pub const DAEMON_CLOSE_PATH: &str = "/daemon/close";
/// Tells the daemon the CI's runner name of the user: [`RunnerName`] in,
/// `()` out.
pub const DAEMON_RUNNER_PATH: &str = "/daemon/runner";
/// A shim asks what to run: [`ShimSpecRequest`] in, [`ShimSpec`] out.
pub const DAEMON_SHIM_SPEC_PATH: &str = "/daemon/shim-spec";
/// The worker tells the daemon which graphs its document holds, for the
/// tabs that show them: [`GraphSync`] in, `()` out.
pub const DAEMON_GRAPHS_PATH: &str = "/daemon/graphs";
/// Held open by a process of the user for as long as it wants to learn that
/// the daemon went away: the daemon writes nothing on it, so its end is the
/// daemon's. Nothing in, nothing out.
pub const DAEMON_WATCH_PATH: &str = "/daemon/watch";
/// A user's workspace: the `zeughaus-workspace` control exchange; any access
/// of the user.
pub const WORKSPACE_PATH: &str = "/workspace";

/// The most one frame of the local API carries: a spec holds an
/// environment and the secrets a log masks.
pub const MAX_DAEMON_FRAME_BYTES: usize = 1 << 20;

/// What a user's graph document says about the graphs a pane may show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSync {
    /// The top-level graphs the worker executes, in id order.
    pub owned: Vec<u64>,
    /// Every node's display name: any container may be open in a pane.
    pub names: BTreeMap<u64, String>,
    /// Every node id the document holds.
    pub exists: BTreeSet<u64>,
}

/// How a terminal's size follows its viewers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizePolicy {
    /// The size the viewers ask for.
    Follow,
    /// The size it started with, whoever views it.
    Fixed,
}

/// Where a terminal appears in its user's workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Placement {
    /// In no tab: a job's terminal, opened from its node or run.
    Detached,
    /// A tab of the locked `Triggered` group.
    Triggered,
    /// A tab of the locked group of a repository, by origin.
    Project(String),
}

/// Which secret documents the terminal's OpenBao token reads (zeughaus_link::secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretDocs {
    None,
    /// A pane's shell: the global shell document.
    Pane,
    /// A project's work shell, by origin.
    Work(String),
    /// An agent session of a project, by origin.
    Session(String),
}

/// What to run in a new terminal.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub kind: ActivityKind,
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    /// `None` is the user's home.
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub size: SizePolicy,
    pub placement: Placement,
    /// Values the log never shows: each is replaced by `*` of its length.
    pub masks: Vec<String>,
    /// The fingerprint of the CI that archives the log, which then decides
    /// when the shim releases rows and when it exits.
    pub archive: Option<String>,
    pub secrets: SecretDocs,
}

/// Leaves out the environment and the masks, which may hold secrets.
impl std::fmt::Debug for SpawnRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnRequest")
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &self.env.len())
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("size", &self.size)
            .field("placement", &self.placement)
            .field("masks", &self.masks.len())
            .field("archive", &self.archive)
            .field("secrets", &self.secrets)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnReply {
    pub terminal: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRequest {
    pub terminal: u64,
}

/// The log annotation a shim records when its child exits: [`RunExit`] in
/// the format of a run's exit record (`code=<n|none>`, `killed=<bool>`).
pub const EXIT_ANNOTATION: &str = "exit";

/// How a terminal's child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunExit {
    pub code: Option<i32>,
    pub killed: bool,
}

impl RunExit {
    /// The value of the [`EXIT_ANNOTATION`].
    pub fn annotation(&self) -> String {
        let code = self
            .code
            .map_or_else(|| "none".to_owned(), |c| c.to_string());
        format!("code={code}\nkilled={}\n", self.killed)
    }

    /// An [`EXIT_ANNOTATION`] value; `None` when it names no `code=`.
    pub fn from_annotation(text: &str) -> Option<RunExit> {
        let mut exit = RunExit {
            code: None,
            killed: false,
        };
        let mut seen = false;
        for line in text.lines() {
            if let Some(code) = line.strip_prefix("code=") {
                exit.code = code.parse().ok();
                seen = true;
            } else if let Some(killed) = line.strip_prefix("killed=") {
                exit.killed = killed == "true";
            }
        }
        seen.then_some(exit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseRequest {
    pub terminal: u64,
}

/// The CI's name for a user's worker, which every terminal of the user
/// carries as `ZEUGHAUS_RUNNER`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerName {
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimSpecRequest {
    pub terminal: u64,
}

/// Everything a shim needs: the spawn request, the log it records, its
/// terminal id, the annotations of the log, and the user's runner name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimSpec {
    pub spawn: SpawnRequest,
    pub log: [u8; 16],
    pub terminal: u64,
    pub annotations: BTreeMap<String, String>,
    pub ci_runner: Option<String>,
    /// The host's alias, as `ZEUGHAUS_HOST`.
    pub host: String,
}

impl std::fmt::Debug for ShimSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShimSpec")
            .field("spawn", &self.spawn)
            .field("terminal", &self.terminal)
            .field("annotations", &self.annotations)
            .field("ci_runner", &self.ci_runner)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// Writes one frame of the local API.
#[cfg(feature = "tokio")]
pub async fn write<W, T>(w: &mut W, msg: &T) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    crate::frame::write_frame_max(w, msg, MAX_DAEMON_FRAME_BYTES).await
}

/// Reads one frame of the local API; `None` at a clean end.
#[cfg(feature = "tokio")]
pub async fn read<R, T>(r: &mut R) -> Result<Option<T>, String>
where
    R: tokio::io::AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    crate::frame::read_frame_max(r, MAX_DAEMON_FRAME_BYTES).await
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::*;

    fn spawn() -> SpawnRequest {
        SpawnRequest {
            kind: ActivityKind::CiJob,
            label: "sim #3 hello".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo hi".into()],
            cwd: Some("/tmp".into()),
            env: vec![("TOKEN".into(), "s3cr3t-value".into())],
            cols: 500,
            rows: 24,
            size: SizePolicy::Fixed,
            placement: Placement::Project("git.example/a/b".into()),
            masks: vec!["s3cr3t-value".into()],
            archive: Some("sha256:ci".into()),
            secrets: SecretDocs::Work("git.example/a/b".into()),
        }
    }

    #[tokio::test]
    async fn a_spec_round_trips_and_its_debug_hides_secrets() {
        let spec = ShimSpec {
            spawn: spawn(),
            log: [9; 16],
            terminal: 4,
            annotations: BTreeMap::from([("zeughaus.kind".into(), "ci_job".into())]),
            ci_runner: Some("home-a-zeughaus".into()),
            host: "home-a".into(),
        };
        let reply: Result<ShimSpec, String> = Ok(spec.clone());
        let mut buf = Vec::new();
        write(&mut buf, &reply).await.unwrap();
        let mut r: &[u8] = &buf;
        assert_eq!(
            read::<_, Result<ShimSpec, String>>(&mut r).await.unwrap(),
            Some(Ok(spec.clone()))
        );
        let text = format!("{spec:?}");
        assert!(!text.contains("s3cr3t-value"), "{text}");
    }

    #[test]
    fn an_exit_annotation_reads_back_as_written() {
        for exit in [
            RunExit {
                code: Some(3),
                killed: false,
            },
            RunExit {
                code: None,
                killed: true,
            },
        ] {
            assert_eq!(RunExit::from_annotation(&exit.annotation()), Some(exit));
        }
        assert_eq!(RunExit::from_annotation("killed=true\n"), None);
    }
}

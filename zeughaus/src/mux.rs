//! The editor's client for a host's workspace: the tabs, groups and splits
//! of one user there, on the daemon's [`WORKSPACE_PATH`], in the mux control
//! codec (`zeughaus-mux`).
//!
//! One long-lived task per host link ([`control`]). It attaches, hands the
//! app a sender for [`TopologyCommand`](zeughaus_mux::TopologyCommand)s, and
//! reports the workspace, command replies and the exchange's state. The
//! terminals the workspace names are not part of it: each is a kraxn session
//! of its own ([`crate::term`]).
//!
//! An exchange that ends is replaced after a pause. What a new exchange
//! does not restore is the application state, so a `Lost` is reported
//! upwards and the next attach starts from the snapshot it answers with.
//!
//! [`user_of`] asks a host whose workspace it opens for this editor when the
//! editor names no user: that is the user its link to the host reaches.
//!
//! Native only, for the same reason as [`crate::feed`]: the wasm editor has
//! no transport to a host.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeughaus_link::daemon::WORKSPACE_PATH;
use zeughaus_link::route::{Address, Service};
use zeughaus_mux::message::{Command, ControlAttached};
use zeughaus_mux::{
    ClientHello, ClientInstanceId, CodecError, CommandReply, ControlAttach, FrameHeader, MAJOR,
    MINOR, Message as Wire, RunnerIncarnation, WorkspaceSnapshot,
};
use zeughaus_route::Duplex;

use crate::transport::{HostRoute, Routing, policy};

/// This editor process, as the daemon names it.
///
/// One id for the whole process and for every reattach, so the daemon can
/// tell this window's exchanges from another editor's.
static CLIENT: LazyLock<ClientInstanceId> = LazyLock::new(|| {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No OS entropy is not a reason to fail to open a workspace. Two
        // `RandomState`s are seeded from the process's own random keys, which
        // is weaker than a CSPRNG and still distinct per process -- and this
        // id names a client, it does not authorize one.
        use std::hash::{BuildHasher, Hasher, RandomState};
        bytes[..8].copy_from_slice(&RandomState::new().build_hasher().finish().to_le_bytes());
        bytes[8..].copy_from_slice(&RandomState::new().build_hasher().finish().to_le_bytes());
    }
    ClientInstanceId::from_bytes(bytes)
});

/// The id this editor attaches with.
pub fn client_instance() -> ClientInstanceId {
    *CLIENT
}

/// Sends topology commands on the control exchange.
pub type CommandSender = mpsc::Sender<Command>;

/// What the control task reports.
#[derive(Debug, Clone)]
pub enum MuxEvent {
    /// The first event: how to send commands. Sent once, before any attach,
    /// so a command made while the first attach is still in flight is queued
    /// rather than lost.
    Ready(CommandSender),
    /// The daemon answered an attach: the whole topology, which is
    /// everything a first paint needs.
    Attached(Box<WorkspaceSnapshot>),
    /// The topology changed.
    Workspace(Box<WorkspaceSnapshot>),
    Reply(CommandReply),
    /// The exchange ended. What is on screen is last-known until the next
    /// [`MuxEvent::Attached`].
    Lost,
}

/// How long an exchange has to last to count as a working one.
///
/// Below it the daemon accepted and then ended the exchange -- it is shutting
/// down, it refused the attach -- and opening another at once is a
/// full-speed loop.
const STABLE_UPTIME: Duration = Duration::from_secs(5);

/// The longest pause between two questions [`user_of`] asks one host: a host
/// that does not let this editor in is asked no more than once a minute.
const ASK_USER_MAX: Duration = Duration::from_secs(60);

/// Attaches to a host's workspace and keeps the attachment for as long as
/// the editor wants it.
///
/// The stream never ends on its own: an ended exchange is a reason to attach
/// again, and the editor stops wanting this by dropping the task.
pub fn control(route: HostRoute) -> impl Stream<Item = MuxEvent> {
    // Room for a burst of snapshots and replies while the UI is mid-redraw.
    // A workspace snapshot is a few hundred bytes.
    iced::stream::channel(64, async move |mut out| {
        let (sender, mut commands) = mpsc::channel(64);
        if out.send(MuxEvent::Ready(sender)).await.is_err() {
            return;
        }

        let mut known: Option<(RunnerIncarnation, u64)> = None;
        let mut attempt = 0u32;
        loop {
            if attempt > 0 {
                tokio::time::sleep(policy().delay(attempt)).await;
            }
            let started = Instant::now();
            let flow = attach(&route, &mut known, &mut commands, &mut out, attempt == 0).await;
            attempt = next_attempt(attempt, started.elapsed());
            match flow {
                Flow::Retry => {
                    if out.send(MuxEvent::Lost).await.is_err() {
                        return;
                    }
                }
                Flow::Stop => return,
            }
        }
    })
}

/// Whether the control task opens another exchange.
enum Flow {
    Retry,
    Stop,
}

/// The attempt number the next exchange carries, given how long the one that
/// just ended lasted. Never zero, so an exchange that ended -- however well it
/// had been going -- is not reopened in the same instant.
fn next_attempt(attempt: u32, lasted: Duration) -> u32 {
    if lasted >= STABLE_UPTIME {
        1
    } else {
        attempt.saturating_add(1).min(16)
    }
}

/// A spawned half of an exchange, stopped when its owner goes away.
///
/// A `JoinHandle` dropped without `abort` leaves the task running: it would
/// hold the stream and its half of the exchange open long after the editor
/// dropped the host. Iced aborts the outer task by dropping its future, so
/// the guard rather than a tidy exit path is what has to stop these.
struct Abort(tokio::task::JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The hello this editor attaches with, naming what it still holds.
fn hello(known: Option<(RunnerIncarnation, u64)>) -> ClientHello {
    ClientHello {
        major: MAJOR,
        minor: MINOR,
        client: client_instance(),
        capabilities: Vec::new(),
        known_incarnation: known.map(|(incarnation, _)| incarnation),
        known_revision: known.map(|(_, revision)| revision),
    }
}

/// Writes the attach and reads its answer.
async fn attached(
    to: &mut (impl AsyncWrite + Unpin),
    from: &mut (impl AsyncRead + Unpin),
    known: Option<(RunnerIncarnation, u64)>,
) -> Result<ControlAttached, String> {
    let attach = Wire::ControlAttach(ControlAttach {
        hello: hello(known),
    });
    write_frame(to, &attach, 0).await?;
    match read_frame(from).await {
        Ok((_, Wire::ControlAttached(attached))) => Ok(attached),
        Ok((_, Wire::Error(error))) => Err(format!("attach refused: {}", error.message)),
        Ok((_, other)) => Err(format!("attach answered with {:?}", other.kind())),
        Err(e) => Err(format!("attach: {e}")),
    }
}

/// One control exchange, from the attach to whatever ends it. `say` is
/// whether a failure to open it is worth a line: the first of a run is.
///
/// The reply half is read by a spawned task rather than by a `select!`
/// branch: a frame is a header and then a body, and a `select!` that cancels
/// between the two would leave the stream pointing into the middle of a
/// message. The command half stays here, because the receiver has to outlive
/// the exchange.
async fn attach(
    route: &HostRoute,
    known: &mut Option<(RunnerIncarnation, u64)>,
    commands: &mut mpsc::Receiver<Command>,
    out: &mut mpsc::Sender<MuxEvent>,
    say: bool,
) -> Flow {
    let Duplex { mut to, mut from } = match route.open(Service::Daemon, WORKSPACE_PATH).await {
        Ok(duplex) => duplex,
        Err(e) => {
            if say {
                eprintln!("[mux] {e}");
            }
            return Flow::Retry;
        }
    };
    let ControlAttached {
        hello, workspace, ..
    } = match attached(&mut to, &mut from, *known).await {
        Ok(attached) => attached,
        Err(e) => {
            eprintln!("[mux] {e}");
            return Flow::Retry;
        }
    };
    let incarnation = hello.incarnation;
    *known = Some((incarnation, workspace.revision));
    let revision = Arc::new(AtomicU64::new(workspace.revision));
    let attached = MuxEvent::Attached(Box::new(workspace));
    if out.send(attached).await.is_err() {
        return Flow::Stop;
    }

    let mut reader = Abort(tokio::spawn(read_control(
        from,
        out.clone(),
        revision.clone(),
    )));
    let flow = loop {
        tokio::select! {
            command = commands.next() => {
                // The app dropped its sender: this host is no longer wanted,
                // and the task with it.
                let Some(command) = command else {
                    break Flow::Stop;
                };
                let request_id = command.request.0;
                if let Err(e) = write_frame(&mut to, &Wire::Command(command), request_id).await {
                    eprintln!("[mux] command: {e}");
                    break Flow::Retry;
                }
            }
            // The daemon ended the reply half: the attachment is over, and
            // what is on screen is last-known until the next one.
            _ = &mut reader.0 => break Flow::Retry,
        }
    };
    // The reply half belongs to this exchange; whatever it had left to say
    // is about a state the next attach replaces. `Abort` would do this on
    // drop as well; doing it here is what makes the order obvious.
    reader.0.abort();
    *known = Some((incarnation, revision.load(Ordering::Relaxed)));
    flow
}

/// Reads the control exchange's reply half until it ends.
async fn read_control(
    mut from: impl AsyncRead + Unpin,
    mut out: mpsc::Sender<MuxEvent>,
    revision: Arc<AtomicU64>,
) {
    loop {
        let message = match read_frame(&mut from).await {
            Ok((_, message)) => message,
            Err(ReadError::Ended) => return,
            Err(e) => {
                eprintln!("[mux] control: {e}");
                return;
            }
        };
        let event = match message {
            Wire::WorkspaceSnapshot(snapshot) => {
                revision.store(snapshot.revision, Ordering::Relaxed);
                MuxEvent::Workspace(Box::new(snapshot))
            }
            Wire::CommandReply(reply) => MuxEvent::Reply(reply),
            Wire::Error(error) => {
                eprintln!("[mux] control: {}", error.message);
                continue;
            }
            // A kind that does not belong on this exchange is the daemon's
            // bug, not a reason to tear the attachment down.
            other => {
                eprintln!("[mux] control: unexpected {:?}", other.kind());
                continue;
            }
        };
        if out.send(event).await.is_err() {
            return;
        }
    }
}

/// Whose workspace `host` opens for this editor when the editor names no
/// user: the user the host's `allow` gives this editor's key, or on this
/// machine the user this editor runs as.
async fn principal(routing: &Routing, host: &str) -> Result<String, String> {
    let to = Address {
        user: None,
        service: Service::Daemon,
    };
    let Duplex {
        to: mut request,
        mut from,
    } = routing.open(host, to, WORKSPACE_PATH).await?;
    let principal = attached(&mut request, &mut from, None)
        .await?
        .hello
        .principal;
    // A user name is the second half of a link's key and a path segment on
    // the host: one that cannot be either is no user.
    if principal.is_empty() || principal.contains('/') {
        return Err(format!("the host names its user {principal:?}"));
    }
    Ok(principal)
}

/// Asks `host` whose workspace it opens for this editor until it answers:
/// a host that is not reachable yet, or that does not let this editor in, is
/// asked again after a pause that doubles up to a minute.
pub async fn user_of(routing: Arc<Routing>, host: String) -> String {
    let mut pause = Duration::from_secs(1);
    let mut said = false;
    loop {
        match principal(&routing, &host).await {
            Ok(user) => return user,
            Err(e) => {
                if !said {
                    eprintln!("[mux] host {host}: {e}; asking again");
                    said = true;
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(ASK_USER_MAX);
            }
        }
    }
}

/// Why a frame could not be read.
#[derive(Debug)]
enum ReadError {
    /// The stream ended cleanly between frames.
    Ended,
    /// The stream failed or ended inside a frame.
    Io(std::io::Error),
    Codec(CodecError),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Ended => f.write_str("stream ended"),
            ReadError::Io(e) => write!(f, "{e}"),
            ReadError::Codec(e) => write!(f, "{e}"),
        }
    }
}

/// Reads one frame. `Ended` only when the stream finished exactly at a
/// frame boundary.
///
/// The header is decoded -- and its length bounded by the kind -- before a
/// single body byte is read, so a peer cannot make this process allocate
/// more than the kind allows.
async fn read_frame(from: &mut (impl AsyncRead + Unpin)) -> Result<(FrameHeader, Wire), ReadError> {
    let mut header = [0u8; FrameHeader::LEN];
    match from.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(ReadError::Ended),
        Err(e) => return Err(ReadError::Io(e)),
    }
    let header = FrameHeader::decode(&header).map_err(ReadError::Codec)?;
    let mut body = vec![0u8; header.length as usize];
    from.read_exact(&mut body).await.map_err(ReadError::Io)?;
    let message = Wire::decode(header.kind, &body).map_err(ReadError::Codec)?;
    Ok((header, message))
}

/// Writes one frame. The message is encoded whole first, so a frame is either
/// written completely or not at all -- a half-written body would desynchronize
/// the stream for good.
async fn write_frame(
    to: &mut (impl AsyncWrite + Unpin),
    message: &Wire,
    request_id: u64,
) -> Result<(), String> {
    let bytes = message
        .encode(request_id)
        .map_err(|e| format!("encode {:?}: {e}", message.kind()))?;
    to.write_all(&bytes)
        .await
        .map_err(|e| format!("write {:?}: {e}", message.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_id_is_one_per_process() {
        assert_eq!(client_instance(), client_instance());
        assert_ne!(client_instance().0, [0u8; 16]);
    }

    #[test]
    fn a_short_exchange_is_paced_but_a_long_one_is_not() {
        // An exchange the daemon ends at once backs off further each time.
        assert_eq!(next_attempt(0, Duration::from_millis(5)), 1);
        assert_eq!(next_attempt(1, Duration::from_millis(5)), 2);
        // One that served for a while is reopened after the shortest wait
        // there is, not after the last drop's backoff.
        assert_eq!(next_attempt(9, STABLE_UPTIME), 1);
        // And the backoff is bounded, so the delay cannot overflow.
        assert_eq!(next_attempt(u32::MAX, Duration::ZERO), 16);
    }
}

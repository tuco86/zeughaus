//! The editor's client for a host's graphs: the document its user's worker
//! holds, and the edits that change it.
//!
//! One long-lived task per host link, on one routed exchange to the worker's
//! [`GRAPH_PATH`] at a time. It attaches, reports the whole document, then
//! every change the worker applies, and writes the edits the editor sends.
//! The worker is the only writer of the document: an edit that is applied
//! comes back as a change, one that is not comes back as a refusal.
//!
//! An exchange that ends is reported upwards as `Lost` and replaced after a
//! pause; the next attach starts over from a fresh document.
//!
//! Native only, for the same reason as [`crate::mux`]: the browser editor
//! has no transport to a host.

use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeughaus_core::GraphDocument;
use zeughaus_link::route::Service;
use zeughaus_link::{GRAPH_MAJOR, GRAPH_PATH, GraphChange, GraphEdit, GraphMessage};
use zeughaus_route::Duplex;

use crate::transport::{HostRoute, policy};

/// Sends edits, each with the request number the worker echoes in a refusal.
pub type EditSender = mpsc::UnboundedSender<(u64, GraphEdit)>;

/// What the graph task reports.
#[derive(Debug, Clone)]
pub enum GraphEvent {
    /// The worker's whole document: what this editor shows for that host
    /// is exactly this.
    Attached {
        document: GraphDocument,
    },
    Changed(GraphChange),
    /// The worker turned an edit down; the exchange is restarted, which
    /// brings the document back in line with what the worker holds.
    Refused(String),
    /// The exchange ended. What is on screen is last-known until the next
    /// [`GraphEvent::Attached`].
    Lost,
}

/// How long an exchange has to last to count as a working one. Below it the
/// worker accepted and then ended the exchange, and opening another at once
/// is a full-speed loop.
const STABLE_UPTIME: Duration = Duration::from_secs(5);

/// Attaches to a host's graphs and keeps the attachment for as long as the
/// editor wants it.
///
/// `edits` outlives the exchanges: an edit made while disconnected is
/// written after the next attach. The stream ends when the editor drops the
/// sender of `edits`.
pub fn attach(
    route: HostRoute,
    mut edits: mpsc::UnboundedReceiver<(u64, GraphEdit)>,
) -> impl Stream<Item = GraphEvent> {
    // Room for a burst of changes while the UI is mid-redraw.
    iced::stream::channel(256, async move |mut out| {
        // An edit taken from the receiver that could not be written: it goes
        // out first after the next attach.
        let mut carry: Option<(u64, GraphEdit)> = None;
        let mut attempt = 0u32;
        loop {
            if attempt > 0 {
                tokio::time::sleep(policy().delay(attempt)).await;
            }
            let started = Instant::now();
            let flow = exchange(&route, &mut edits, &mut carry, &mut out, attempt == 0).await;
            attempt = next_attempt(attempt, started.elapsed());
            match flow {
                Flow::Retry => {
                    if out.send(GraphEvent::Lost).await.is_err() {
                        return;
                    }
                }
                Flow::Stop => return,
            }
        }
    })
}

/// Whether the task opens another exchange.
enum Flow {
    Retry,
    Stop,
}

/// The attempt number the next exchange carries, given how long the one that
/// just ended lasted. Never zero, so an exchange that ended is not reopened
/// in the same instant.
fn next_attempt(attempt: u32, lasted: Duration) -> u32 {
    if lasted >= STABLE_UPTIME {
        1
    } else {
        attempt.saturating_add(1).min(16)
    }
}

/// A spawned half of an exchange, stopped when its owner goes away. Iced
/// aborts the outer task by dropping its future, so the guard rather than a
/// tidy exit path is what has to stop the reader.
struct Abort(tokio::task::JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One exchange, from the attach to whatever ends it. `say` is whether a
/// failure to open it is worth a line: the first of a run of them is.
///
/// The reply half is read by a spawned task rather than by a `select!`
/// branch: a frame is a length and then a body, and a `select!` that cancels
/// between the two would leave the stream in the middle of a message.
async fn exchange(
    route: &HostRoute,
    edits: &mut mpsc::UnboundedReceiver<(u64, GraphEdit)>,
    carry: &mut Option<(u64, GraphEdit)>,
    out: &mut mpsc::Sender<GraphEvent>,
    say: bool,
) -> Flow {
    let Duplex { mut to, mut from } = match route.open(Service::Worker, GRAPH_PATH).await {
        Ok(duplex) => duplex,
        Err(e) => {
            if say {
                eprintln!("[graph] {e}");
            }
            return Flow::Retry;
        }
    };
    if let Err(e) = write_message(&mut to, &GraphMessage::Attach { major: GRAPH_MAJOR }).await {
        eprintln!("[graph] attach: {e}");
        return Flow::Retry;
    }
    let (revision, document) = match read_message(&mut from).await {
        Ok(Some(GraphMessage::Attached { revision, document })) => (revision, document),
        Ok(Some(GraphMessage::Refused { message, .. })) => {
            eprintln!("[graph] attach refused: {message}");
            return Flow::Retry;
        }
        Ok(Some(_)) => {
            eprintln!("[graph] attach answered with an unexpected message");
            return Flow::Retry;
        }
        Ok(None) => return Flow::Retry,
        Err(e) => {
            eprintln!("[graph] attach: {e}");
            return Flow::Retry;
        }
    };
    if out.send(GraphEvent::Attached { document }).await.is_err() {
        return Flow::Stop;
    }

    let mut reader = Abort(tokio::spawn(read_changes(from, out.clone(), revision)));
    if let Some((id, edit)) = carry.take()
        && let Err(e) = write_edit(&mut to, id, edit, carry).await
    {
        eprintln!("[graph] edit: {e}");
        return Flow::Retry;
    }
    loop {
        tokio::select! {
            edit = edits.next() => {
                // The app dropped its sender: this host is no longer wanted,
                // and the task with it.
                let Some((id, edit)) = edit else {
                    break Flow::Stop;
                };
                if let Err(e) = write_edit(&mut to, id, edit, carry).await {
                    eprintln!("[graph] edit: {e}");
                    break Flow::Retry;
                }
            }
            // The worker ended the reply half, or sent something that ends
            // the exchange: what is on screen is last-known until the next
            // attach.
            _ = &mut reader.0 => break Flow::Retry,
        }
    }
}

/// Writes one edit, keeping it in `carry` when the write fails so the next
/// exchange sends it.
async fn write_edit(
    to: &mut (impl AsyncWrite + Unpin),
    id: u64,
    edit: GraphEdit,
    carry: &mut Option<(u64, GraphEdit)>,
) -> Result<(), String> {
    let message = GraphMessage::Edit { request: id, edit };
    let written = write_message(to, &message).await;
    if written.is_err()
        && let GraphMessage::Edit { edit, .. } = message
    {
        *carry = Some((id, edit));
    }
    written
}

/// Reads the exchange's reply half until it ends, forwarding what the app
/// acts on. Ends the exchange (by returning) on a gap in the revisions, a
/// refusal -- after forwarding it -- or anything it does not understand.
async fn read_changes(
    mut from: impl AsyncRead + Unpin,
    mut out: mpsc::Sender<GraphEvent>,
    start: u64,
) {
    let mut last = start;
    loop {
        let message = match read_message(&mut from).await {
            Ok(Some(message)) => message,
            Ok(None) => return,
            Err(e) => {
                eprintln!("[graph] {e}");
                return;
            }
        };
        match message {
            GraphMessage::Changed { revision, change } => {
                if revision != last.wrapping_add(1) {
                    eprintln!("[graph] revision {revision} after {last}: attaching again");
                    return;
                }
                last = revision;
                if out.send(GraphEvent::Changed(change)).await.is_err() {
                    return;
                }
            }
            // A reader that fell too far behind is sent the whole document
            // again instead of the changes it missed.
            GraphMessage::Attached { revision, document } => {
                last = revision;
                if out.send(GraphEvent::Attached { document }).await.is_err() {
                    return;
                }
            }
            GraphMessage::Refused { message, .. } => {
                let _ = out.send(GraphEvent::Refused(message)).await;
                return;
            }
            _ => {
                eprintln!("[graph] unexpected message from the worker");
                return;
            }
        }
    }
}

/// Writes one message. Encoded whole first, so a frame is either written
/// completely or not at all.
async fn write_message(
    to: &mut (impl AsyncWrite + Unpin),
    message: &GraphMessage,
) -> Result<(), String> {
    let frame = message.encode()?;
    to.write_all(&frame)
        .await
        .map_err(|e| format!("write: {e}"))
}

/// Reads one message, or `None` when the stream ended cleanly. The length is
/// validated before the body is allocated.
async fn read_message(from: &mut (impl AsyncRead + Unpin)) -> Result<Option<GraphMessage>, String> {
    let mut header = [0u8; 4];
    // A stream that ended arrives here as a short read, not as an error.
    if from.read_exact(&mut header).await.is_err() {
        return Ok(None);
    }
    let length = GraphMessage::body_len(header)?;
    let mut payload = vec![0u8; length];
    from.read_exact(&mut payload)
        .await
        .map_err(|e| format!("body: {e}"))?;
    GraphMessage::decode(&payload).map(Some)
}

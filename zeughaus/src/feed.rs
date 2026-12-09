//! The editor's client for what a worker and a CI report: how a video signal
//! gets from the process that computes it to the node body that draws it,
//! the runtime's events beside it, and the short questions an editor asks.
//!
//! Frames are the one thing the runtime's event stream does not carry. A
//! 3840x2160 RGBA frame is 33 MB, per frame, replicated to every subscriber;
//! scalars travel as runtime events, pixels on exchanges of their own. This
//! module is the dialling half of those -- one long-lived exchange per (source
//! node, pin), asking for the size the node body actually draws, reading
//! [`FrameHeader`]-prefixed frames until the editor stops wanting them -- and
//! of the event stream beside it.
//!
//! A host's worker and daemon are reached through routed exchanges
//! ([`HostRoute`]), one per request: a long exchange (events, a feed, the
//! activity) keeps its request half open for as long as the editor follows,
//! a one-shot request ends its half once written and reads the reply to its
//! end. What a new exchange does not restore is what was said on the old
//! one, so every events exchange starts with a fresh snapshot.
//!
//! A CI is dialled at its pinned URL. Every such address is dialled once
//! through [`first_dial`] and kept alive by weida from then on; what this
//! module owns is what a redial does not restore: the snapshot a
//! subscription needs after a gap.
//!
//! Native only: the wasm editor has no sync layer, so it never learns where a
//! runtime serves frames and has nothing to dial.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use weida::{PeerEvent, PeerEvents, Requester};
use zeughaus_core::Image;
use zeughaus_link::frame::{read_bytes_frame, write_bytes_frame, write_json_frame};
use zeughaus_link::route::Service;
use zeughaus_link::{
    ACTIVITY_PATH, CI_PATH, CiReply, CiRequest, EVENTS_PATH, EventsRequest, FEED_PATH, FeedRequest,
    FrameHeader, HOLD_PATH, HoldReply, HoldRequest, MAX_CI_REPLY_BYTES, MAX_EVENT_BYTES,
    MAX_HOLD_BYTES, MAX_SNAPSHOT_BYTES, RuntimeEvent, SNAPSHOT_PATH, Snapshot, TOPIC_ACTIVITY,
    TOPIC_CI, TOPIC_EDGE, TOPIC_ERROR, TOPIC_MACHINE, TOPIC_OUTPUT, TRIGGERS_PATH, TriggerRequest,
    ladder,
};
use zeughaus_route::Duplex;

use crate::transport::{Endpoint, HostRoute, QUIC, client_tls, explain, first_dial, policy};

/// The most a feed request may take on its exchange: the bound the worker
/// reads it with.
const FEED_REQUEST_MAX: usize = 4096;

/// Which feed: one output pin of one node in the shared graph.
///
/// The *source* pin, not the Display node that draws it -- two Display nodes
/// watching the same pin are one feed, because the frame they need is the same
/// frame.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FeedKey {
    pub node_id: u64,
    pub pin: Arc<str>,
}

/// Everything one feed task needs: where to open it, what to ask for, and
/// which generation of the feed it is.
#[derive(Debug, Clone)]
pub struct FeedSpec {
    pub route: HostRoute,
    pub key: FeedKey,
    /// Distinguishes this feed from the one it replaced. See [`Frame::epoch`].
    pub epoch: u64,
    /// Requested frame height, snapped to a [`ladder`] tier. `0` means "source
    /// resolution". See [`requested_tier`] for why the width is not part of it.
    pub tier: u32,
}

/// Orders frames within one feed.
///
/// `seq` is monotonic within one exchange, but a feed opens another after a
/// drop and the new one numbers its frames from zero -- so the stream counter
/// has to come first, or every frame after a reconnect would look older than
/// the last one before it. Lexicographic by derive: stream, then sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FrameOrder {
    pub stream: u64,
    pub seq: u64,
}

/// One frame on its way to the UI.
pub struct Frame {
    pub key: FeedKey,
    /// Which feed generation produced it. Assigned by the editor when it opened
    /// the feed, so a frame still in flight from a feed that has been replaced
    /// -- by a resize, a route change, a graph reload -- is recognizable and
    /// can be refused.
    pub epoch: u64,
    pub order: FrameOrder,
    pub image: Image,
}

/// Cloning shares the pixels; `Image` is `Arc`-backed, so this is not a copy of
/// the frame. `Message` requires `Clone` and a frame must not pay 33 MB for it.
impl Clone for Frame {
    fn clone(&self) -> Self {
        Frame {
            key: self.key.clone(),
            epoch: self.epoch,
            order: self.order,
            image: self.image.clone(),
        }
    }
}

/// Geometry only: `Message` derives `Debug`, and a derived one here would print
/// a frame's every byte into a log line.
impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("node_id", &self.key.node_id)
            .field("pin", &self.key.pin)
            .field("epoch", &self.epoch)
            .field("stream", &self.order.stream)
            .field("seq", &self.order.seq)
            .field("width", &self.image.width())
            .field("height", &self.image.height())
            .finish()
    }
}

/// The frame height to ask for, given the size a node body draws at.
///
/// The height only. The runtime bounds the height by a [`ladder`] tier and takes
/// the aspect ratio from the source, so a 3840x2160 frame served at tier 240
/// arrives as 427x240 -- wider than a 240-wide node body, which the node's
/// `ContentFit::Contain` letterboxes. Asking for a width as well would not
/// narrow that frame; it would only split one tier into a separate scaling pass
/// per viewer width, which is exactly the sharing the ladder exists for.
///
/// Snapping to a tier is what keeps a resize from restarting the feed: only
/// crossing a tier changes the request, not every pixel of a drag. A body taller
/// than the largest tier asks for `0`, the protocol's "send it at source
/// resolution" -- at that size there is nothing left to save by scaling. A
/// degenerate zero-height body is clamped to one pixel instead, so a node
/// momentarily laid out at zero does not accidentally ask for a 33 MB frame.
pub fn requested_tier(size: iced::Size) -> u32 {
    ladder::tier_for(size.height.max(1.0) as u32).unwrap_or(0)
}

/// The tier that satisfies both requests, for two Display nodes sharing a feed.
///
/// `0` means "source resolution", so it wins over any finite tier rather than
/// losing a plain `max`.
pub fn widen(a: u32, b: u32) -> u32 {
    if a == 0 || b == 0 { 0 } else { a.max(b) }
}

/// What the runtime told this editor about the graph it is executing.
#[derive(Debug, Clone)]
pub enum Traffic {
    /// The whole current output set, answering a late join.
    Snapshot(Snapshot),
    /// One thing that just happened.
    Event(RuntimeEvent),
    /// The subscription dropped; values are stale until the next `Snapshot`.
    Lost,
}

/// How long an exchange has to last to count as a working one.
///
/// Below this it is a peer that accepts and then ends the exchange -- a pin
/// it no longer serves, a worker that is restarting, a route that refuses --
/// and asking it again immediately is a full-speed loop of exchanges. Above
/// it, the peer was serving and merely stopped, which deserves the shortest
/// wait there is.
const STABLE_UPTIME: Duration = Duration::from_secs(5);

/// The attempt number the next exchange carries, given how long the one that
/// just ended lasted.
///
/// Never zero: the loop sleeps for any attempt above zero, and an exchange
/// that ended -- however well it had been going -- must not be reopened in
/// the same instant. Resetting to the *first* delay rather than to none is
/// what bounds it: a peer that served and then ended the stream would
/// otherwise reset the backoff to nothing and be asked again at once, forever.
fn next_attempt(attempt: u32, lasted: Duration) -> u32 {
    if lasted >= STABLE_UPTIME {
        return 1;
    }
    attempt.saturating_add(1)
}

/// Whether the editor still takes what a task reads.
enum Wanted {
    Yes,
    No,
}

/// Every topic a worker publishes: an editor draws all of them.
fn every_topic() -> Vec<String> {
    [
        TOPIC_OUTPUT,
        TOPIC_EDGE,
        TOPIC_ERROR,
        TOPIC_MACHINE,
        TOPIC_CI,
        TOPIC_ACTIVITY,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Follows a host's worker's events for as long as the editor wants them.
///
/// The stream never ends on its own: an exchange that ended is a reason to
/// open another, and the editor stops wanting this by dropping the task.
/// Every exchange asks for the topics first and the snapshot after, so an
/// event between the two is not lost and `seq` resolves the overlap; every
/// end says `Lost` downstream once a snapshot was on screen.
pub fn events(route: HostRoute) -> impl Stream<Item = Traffic> {
    // Room for a burst of events while the UI is mid-redraw. Unlike frames
    // these are a few hundred bytes each, so buffering them is cheap and
    // dropping one loses a value nothing else will restate.
    iced::stream::channel(64, async move |mut out| {
        let policy = policy();
        let mut attempt = 0u32;
        loop {
            if attempt > 0 {
                tokio::time::sleep(policy.delay(attempt)).await;
            }
            let started = Instant::now();
            // Whether a snapshot is on screen. Only then is there state that
            // can go stale, and only then is a loss worth reporting.
            let mut served = false;
            match follow_events(&route, &mut out, &mut served).await {
                Ok(Wanted::No) => return,
                Ok(Wanted::Yes) => {}
                // The first failure of a run of them is worth a line; a host
                // that stays away is not worth one per attempt.
                Err(e) if attempt == 0 || served => eprintln!("[traffic] {e}"),
                Err(_) => {}
            }
            if served && out.send(Traffic::Lost).await.is_err() {
                return;
            }
            attempt = next_attempt(attempt, started.elapsed());
        }
    })
}

/// One events exchange, from the topics to whatever ends it.
async fn follow_events(
    route: &HostRoute,
    out: &mut mpsc::Sender<Traffic>,
    served: &mut bool,
) -> Result<Wanted, String> {
    let Duplex { mut to, mut from } = route.open(Service::Worker, EVENTS_PATH).await?;
    let request = EventsRequest {
        topics: every_topic(),
    };
    write_json_frame(&mut to, &request, MAX_EVENT_BYTES)
        .await
        .map_err(|e| format!("events: {e}"))?;
    let snapshot = snapshot(route).await?;
    if out.send(Traffic::Snapshot(snapshot)).await.is_err() {
        return Ok(Wanted::No);
    }
    *served = true;
    let wanted = loop {
        let frame = match read_bytes_frame(&mut from, MAX_EVENT_BYTES).await {
            Ok(Some(frame)) => frame,
            Ok(None) => break Wanted::Yes,
            Err(e) => return Err(format!("events: {e}")),
        };
        // A kind this editor does not know yet is skipped, not a reason to
        // end the exchange: the worker may be newer.
        let Some(event) = RuntimeEvent::decode(&frame) else {
            eprintln!(
                "[traffic] skipped a malformed event ({} bytes)",
                frame.len()
            );
            continue;
        };
        if out.send(Traffic::Event(event)).await.is_err() {
            break Wanted::No;
        }
    };
    // The request half was open until here: its end tells the worker this
    // editor left.
    drop(to);
    Ok(wanted)
}

/// A worker's whole current output set.
async fn snapshot(route: &HostRoute) -> Result<Snapshot, String> {
    let encoded = one_shot(
        route,
        Service::Worker,
        SNAPSHOT_PATH,
        &[],
        MAX_SNAPSHOT_BYTES,
    )
    .await?;
    Snapshot::decode(&encoded).ok_or_else(|| "snapshot: malformed".to_owned())
}

/// Reads a reply to its end; one longer than `cap` bytes is refused.
async fn read_reply(from: &mut (impl AsyncRead + Unpin), cap: usize) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    from.take(cap as u64 + 1).read_to_end(&mut body).await?;
    if body.len() > cap {
        return Err(std::io::Error::other(format!(
            "the reply is longer than {cap} bytes"
        )));
    }
    Ok(body)
}

/// One request and its reply on an exchange of its own: the request half
/// ends once written, which is what lets the peer answer.
async fn one_shot(
    route: &HostRoute,
    service: Service,
    path: &str,
    request: &[u8],
    cap: usize,
) -> Result<Vec<u8>, String> {
    let Duplex { mut to, mut from } = route.open(service, path).await?;
    let sent = async {
        to.write_all(request).await?;
        to.shutdown().await
    };
    sent.await.map_err(|e| format!("{path}: {e}"))?;
    read_reply(&mut from, cap)
        .await
        .map_err(|e| format!("{path}: {e}"))
}

/// Follows a CI's events for as long as the editor wants them.
///
/// The stream never ends on its own, for the same reason [`frames`] does not:
/// the editor stops wanting this by dropping the task. Weida keeps the two
/// addresses -- the event topic and the snapshot endpoint -- alive across a
/// lost connection and re-sends the filter on the redialled one. What it does
/// not restore is what was published in the gap, so every `Connected` asks for
/// a snapshot, and every `Lost` says so downstream.
///
/// The stream does end when weida gives the address up: a CI that came back
/// with another identity is a stranger to the address that was dialled, and
/// `zeughaus.toml` names the replacement, which reconciliation dials.
pub fn ci_events(endpoint: Endpoint) -> impl Stream<Item = Traffic> {
    iced::stream::channel(64, async move |mut out| {
        let Some(quic) = QUIC.as_ref() else {
            eprintln!("[traffic] no QUIC runtime");
            return;
        };
        let (events_url, snapshot_url) =
            match (endpoint.path(EVENTS_PATH), endpoint.path(SNAPSHOT_PATH)) {
                (Ok(events), Ok(snapshot)) => (events, snapshot),
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("[traffic] {e}");
                    return;
                }
            };

        let subscriber = quic.subscriber(client_tls());
        // Watched from before the dial, so the first `Connected` is seen like
        // every later one: it is what asks for a snapshot.
        let mut link = subscriber.events();
        // The empty filter is every topic. Registered before the dial, so it
        // is sent as part of attaching to every connection the address gets,
        // the first and each redial alike; subscribing before asking for the
        // snapshot is what keeps an event between the two from being lost,
        // with `seq` resolving the overlap.
        if let Err(e) = subscriber.subscribe("").await {
            eprintln!("[traffic] subscribe: {e}");
            return;
        }
        let requester = quic.requester(client_tls());
        let mut snapshots = requester.events();
        if let Err(e) = first_dial(&events_url, || subscriber.connect(&events_url)).await {
            eprintln!("[traffic] {e}");
            return;
        }
        if let Err(e) = first_dial(&snapshot_url, || requester.connect(&snapshot_url)).await {
            eprintln!("[traffic] {e}");
            return;
        }

        // Whether a snapshot is on screen. Only then is there state that can
        // go stale, and only then is a loss worth reporting.
        let mut served = false;
        loop {
            tokio::select! {
                event = link.recv() => {
                    let resync = match event {
                        // The endpoint is gone, which for one this task owns
                        // means the task is ending.
                        None => return,
                        Some(PeerEvent::Connected { .. }) => true,
                        Some(PeerEvent::Retrying { .. }) => continue,
                        Some(PeerEvent::Lost { cause, .. }) => {
                            eprintln!("[traffic] CI lost: {cause}");
                            false
                        }
                        // Whether a `Connected` was among the missed ones is
                        // unknowable; what the address is now is not.
                        Some(PeerEvent::Missed(n)) => {
                            eprintln!("[traffic] missed {n} peer event(s)");
                            subscriber.peer_count() > 0
                        }
                        Some(PeerEvent::GaveUp { why, .. }) => {
                            eprintln!("[traffic] {}", explain(&why));
                            if served {
                                let _ = out.send(Traffic::Lost).await;
                            }
                            return;
                        }
                    };
                    if resync {
                        match ci_snapshot(&requester, &mut snapshots).await {
                            Ok(snapshot) => {
                                if out.send(Traffic::Snapshot(snapshot)).await.is_err() {
                                    return;
                                }
                                served = true;
                            }
                            Err(e) => eprintln!("[traffic] {e}"),
                        }
                    } else if served {
                        served = false;
                        // Values on screen are last-known, not wrong; saying
                        // so is the honest state until a snapshot replaces them.
                        if out.send(Traffic::Lost).await.is_err() {
                            return;
                        }
                    }
                }
                message = subscriber.recv() => {
                    let message = match message {
                        Ok(message) => message,
                        Err(e) => {
                            eprintln!("[traffic] subscription: {e}");
                            return;
                        }
                    };
                    let payload = match message.collect(MAX_EVENT_BYTES).await {
                        Ok(payload) => payload,
                        Err(e) => {
                            eprintln!("[traffic] event: {e}");
                            continue;
                        }
                    };
                    let Some(event) = RuntimeEvent::decode(&payload) else {
                        eprintln!(
                            "[traffic] skipped a malformed event ({} bytes)",
                            payload.len()
                        );
                        continue;
                    };
                    if out.send(Traffic::Event(event)).await.is_err() {
                        return;
                    }
                }
            }
        }
    })
}

/// Asks a CI for its whole current output set.
///
/// The snapshot endpoint is its own address and comes back on its own
/// schedule, so a request that fails on the connection waits for that
/// address's next `Connected` rather than for the subscription's. A request
/// on an address weida is still redialling waits inside `request`; one on an
/// address weida gave up fails at once, which is why the wait ends on
/// `GaveUp` instead of turning into a loop on the loss cause.
async fn ci_snapshot(requester: &Requester, link: &mut PeerEvents) -> Result<Snapshot, String> {
    loop {
        let reply = match requester.request(b"").await {
            Ok(reply) => reply,
            Err(e @ (weida::Error::ConnectionLost(_) | weida::Error::Indeterminate)) => {
                eprintln!("[traffic] snapshot: {e}; waiting for the endpoint");
                loop {
                    match link.recv().await {
                        Some(PeerEvent::Connected { .. } | PeerEvent::Missed(_)) => break,
                        Some(PeerEvent::GaveUp { why, .. }) => {
                            return Err(format!("snapshot: {}", explain(&why)));
                        }
                        None => return Err("snapshot: endpoint gone".to_owned()),
                        Some(_) => {}
                    }
                }
                continue;
            }
            Err(e) => return Err(format!("snapshot: {e}")),
        };
        let encoded = reply
            .collect(MAX_SNAPSHOT_BYTES)
            .await
            .map_err(|e| format!("snapshot: {e}"))?;
        return Snapshot::decode(&encoded).ok_or_else(|| "snapshot: malformed".to_owned());
    }
}

/// Asks a worker to fire a node once.
///
/// No answer worth waiting for -- the editor learns it worked by seeing the
/// value change -- beyond the end of the exchange, which is the receipt. No
/// payload: a press is the bare trigger, and what a node makes of text it
/// was fired with is the business of whoever sends text.
pub async fn trigger(route: HostRoute, node_id: u64) -> Result<(), String> {
    let request = TriggerRequest {
        node_id,
        payload: None,
        external: false,
    };
    one_shot(&route, Service::Worker, TRIGGERS_PATH, &request.encode(), 0)
        .await
        .map(drop)
        .map_err(|e| format!("trigger {node_id}: {e}"))
}

/// Holds a worker or releases it, and reports what it answered: the point
/// of holding is to watch the live runs drain, and the count that says
/// whether they have comes back with the acknowledgement.
pub async fn hold(route: HostRoute, held: bool) -> Result<HoldReply, String> {
    let encoded = one_shot(
        &route,
        Service::Worker,
        HOLD_PATH,
        &HoldRequest { held }.encode(),
        MAX_HOLD_BYTES,
    )
    .await?;
    HoldReply::decode(&encoded).ok_or_else(|| "hold: malformed".to_owned())
}

/// Follows what a host's terminals of the link's user are doing: the whole
/// list first, then each change, again after every exchange that ended.
pub fn activity(route: HostRoute) -> impl Stream<Item = zeughaus_link::activity::ActivityUpdate> {
    iced::stream::channel(16, async move |mut out| {
        let policy = policy();
        let mut attempt = 0u32;
        loop {
            if attempt > 0 {
                tokio::time::sleep(policy.delay(attempt)).await;
            }
            let started = Instant::now();
            match follow_activity(&route, &mut out).await {
                Ok(Wanted::No) => return,
                Ok(Wanted::Yes) => {}
                Err(e) if attempt == 0 => eprintln!("[activity] {e}"),
                Err(_) => {}
            }
            attempt = next_attempt(attempt, started.elapsed());
        }
    })
}

/// One activity exchange, from the whole list to whatever ends it.
async fn follow_activity(
    route: &HostRoute,
    out: &mut mpsc::Sender<zeughaus_link::activity::ActivityUpdate>,
) -> Result<Wanted, String> {
    let Duplex { to, mut from } = route.open(Service::Daemon, ACTIVITY_PATH).await?;
    let wanted = loop {
        match zeughaus_link::activity::read_update(&mut from).await {
            Ok(Some(update)) => {
                if out.send(update).await.is_err() {
                    break Wanted::No;
                }
            }
            Ok(None) => break Wanted::Yes,
            Err(e) => return Err(format!("activity: {e}")),
        }
    };
    // Open until here, for the same reason as an events exchange's.
    drop(to);
    Ok(wanted)
}

/// Asks this machine's worker which projects it lists as openable
/// (`refresh` asks the forges again instead of the worker's cache), or with
/// `facts` what it finds out about one of them.
pub async fn projects(
    route: HostRoute,
    request: zeughaus_link::ProjectsRequest,
) -> Result<zeughaus_link::ProjectsReply, String> {
    let encoded = one_shot(
        &route,
        Service::Worker,
        zeughaus_link::PROJECTS_PATH,
        &request.encode(),
        zeughaus_link::MAX_PROJECTS_REPLY_BYTES,
    )
    .await?;
    zeughaus_link::ProjectsReply::decode(&encoded).ok_or_else(|| "projects: malformed".to_owned())
}

/// Asks a CI one question about its pipelines, machines or job transcripts.
/// The CI's own refusal comes back as the error.
pub async fn ci(endpoint: Endpoint, request: CiRequest) -> Result<CiReply, String> {
    let quic = QUIC.as_ref().ok_or("no QUIC runtime")?;
    let url = endpoint.path(CI_PATH)?;
    let requester = quic.requester(client_tls());
    first_dial(&url, || requester.connect(&url)).await?;
    let reply = requester
        .request(&request.encode())
        .await
        .map_err(|e| format!("ci: {e}"))?;
    let encoded = reply
        .collect(MAX_CI_REPLY_BYTES)
        .await
        .map_err(|e| format!("ci: {e}"))?;
    match CiReply::decode(&encoded) {
        Some(CiReply::Error { message }) => Err(message),
        Some(reply) => Ok(reply),
        None => Err("ci: malformed".to_owned()),
    }
}

/// Streams one feed's frames for as long as the editor wants them.
///
/// The stream never ends on its own. A worker that ends the exchange -- the
/// source stopped producing, the node went away, the route broke -- is a
/// reason to ask again, not a reason to stop wanting video: the editor decides
/// that, and it decides it by dropping this task. Each attempt is a fresh
/// exchange numbering its frames from zero, hence [`FrameOrder::stream`].
pub fn frames(spec: FeedSpec) -> impl Stream<Item = Frame> {
    // Capacity zero: the futures channel still admits one message per sender, so
    // at most one frame waits for the UI while the next is being read. Any more
    // and a viewer that redraws slowly would accumulate frames at 33 MB each
    // instead of just receiving fewer of them.
    iced::stream::channel(0, async move |mut out| {
        let label = format!("[feed] node {} pin {}", spec.key.node_id, spec.key.pin);
        let policy = policy();
        let mut attempt = 0u32;
        for stream in 0.. {
            if attempt > 0 {
                tokio::time::sleep(policy.delay(attempt)).await;
            }
            let started = Instant::now();
            match pump(&spec, stream, &mut out).await {
                // The receiver is gone: nobody is drawing this feed any more.
                Ok(Wanted::No) => return,
                Ok(Wanted::Yes) => {}
                Err(e) if attempt == 0 => eprintln!("{label}: {e}"),
                Err(_) => {}
            }
            attempt = next_attempt(attempt, started.elapsed());
        }
    })
}

/// Opens the exchange, sends the request once, then reads frames until the
/// exchange ends or the receiver goes away.
async fn pump(
    spec: &FeedSpec,
    stream: u64,
    out: &mut mpsc::Sender<Frame>,
) -> Result<Wanted, String> {
    let Duplex { mut to, mut from } = spec.route.open(Service::Worker, FEED_PATH).await?;
    // Width `0`: no bound. The tier bounds the height and the source's aspect
    // ratio does the rest -- see `requested_tier`.
    let ask = FeedRequest::new(spec.key.node_id, &*spec.key.pin, 0, spec.tier);
    write_bytes_frame(&mut to, &ask.encode(), FEED_REQUEST_MAX)
        .await
        .map_err(|e| format!("request: {e}"))?;
    let mut header = [0u8; FrameHeader::LEN];
    let wanted = loop {
        // The feed ending is a clean end of stream, which arrives here as a
        // short read on the header rather than as an error.
        if from.read_exact(&mut header).await.is_err() {
            break Wanted::Yes;
        }
        let Some(head) = FrameHeader::decode(&header) else {
            return Err("implausible frame geometry".to_owned());
        };
        // One frame's pixels at a time. This buffer is the only place a frame is
        // materialized on this side, and it is handed straight to `Image`, which
        // shares it from there on.
        let mut pixels = vec![0u8; head.payload_len()];
        from.read_exact(&mut pixels)
            .await
            .map_err(|e| format!("frame {}: {e}", head.seq))?;
        let frame = Frame {
            key: spec.key.clone(),
            epoch: spec.epoch,
            order: FrameOrder {
                stream,
                seq: head.seq,
            },
            image: Image::from_rgba(head.width, head.height, pixels),
        };
        // Sending is also the backpressure: while the UI has not taken the last
        // frame, nothing is read from the exchange, and flow control slows the
        // worker down instead of queueing frames here.
        if out.send(frame).await.is_err() {
            break Wanted::No;
        }
    };
    // The request half stays open while frames are wanted: its end is how
    // the worker learns the viewer left.
    drop(to);
    Ok(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The point of snapping: a drag that stays inside a tier must produce the
    /// same request, because a different request restarts the feed. Widening the
    /// body must not either -- the runtime bounds the height, not the width.
    #[test]
    fn a_drag_within_a_tier_asks_for_the_same_tier() {
        let a = requested_tier(iced::Size::new(240.0, 150.0));
        assert_eq!(a, requested_tier(iced::Size::new(238.0, 161.0)));
        assert_eq!(a, requested_tier(iced::Size::new(900.0, 150.0)));
        assert_eq!(a, 240);
    }

    /// Crossing a tier is the one thing that must change the request.
    #[test]
    fn crossing_a_tier_asks_for_a_bigger_one() {
        assert_eq!(requested_tier(iced::Size::new(240.0, 300.0)), 360);
    }

    /// Past the largest tier there is nothing left to save by scaling, so the
    /// request becomes the protocol's "source resolution".
    #[test]
    fn a_body_past_the_ladder_asks_for_source_resolution() {
        assert_eq!(requested_tier(iced::Size::new(2000.0, 1500.0)), 0);
    }

    /// A zero-sized layout must not turn into a full-resolution request.
    #[test]
    fn a_degenerate_size_asks_for_the_smallest_tier() {
        assert_eq!(requested_tier(iced::Size::new(0.0, 0.0)), 240);
    }

    /// Two viewers on one pin share a feed, so the shared request has to satisfy
    /// the larger of them -- and "source resolution" is larger than any tier.
    #[test]
    fn a_shared_request_satisfies_both_viewers() {
        assert_eq!(widen(240, 360), 360);
        assert_eq!(widen(240, 0), 0);
    }

    /// Ordering has to put the stream first, or the first frame after a
    /// reconnect (sequence back to zero) would look older than the last one
    /// before it and be dropped forever.
    #[test]
    fn a_reconnected_stream_outranks_the_one_before_it() {
        let before = FrameOrder {
            stream: 0,
            seq: 900,
        };
        let after = FrameOrder { stream: 1, seq: 0 };
        assert!(after > before);
    }

    /// The loop this schedule drives sleeps for any attempt above zero, so
    /// what has to hold is: never zero, growing while the peer keeps
    /// ending the exchange, and back to the shortest wait once one exchange
    /// actually lasted. Resetting to no wait at all asks the peer again at
    /// once and pays an exchange per turn.
    #[test]
    fn an_ended_exchange_always_costs_at_least_one_backoff_step() {
        let brief = Duration::from_millis(20);
        assert_eq!(next_attempt(0, brief), 1, "even the first end waits");
        assert_eq!(next_attempt(1, brief), 2);
        assert_eq!(next_attempt(2, brief), 3, "one that keeps ending waits");
        // Just short of stable is still not stable.
        assert_eq!(next_attempt(3, STABLE_UPTIME - brief), 4);

        // An exchange that lasted is a peer that stopped, not one that
        // refuses: the next ask is the shortest wait, not none.
        assert_eq!(next_attempt(7, STABLE_UPTIME), 1);
        assert_eq!(next_attempt(7, STABLE_UPTIME * 100), 1);

        // And no attempt count wraps back to "ask again immediately".
        assert_eq!(next_attempt(u32::MAX, brief), u32::MAX);
    }

    /// A reply is read to its end, and one past the cap is refused rather
    /// than read into memory without bound.
    #[tokio::test]
    async fn a_reply_past_its_cap_is_refused() {
        let mut reply: &[u8] = b"12345";
        assert_eq!(read_reply(&mut reply, 5).await.expect("fits"), b"12345");
        let mut reply: &[u8] = b"123456";
        assert!(read_reply(&mut reply, 5).await.is_err());
    }

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`).
    mod io {
        use super::*;
        use weida::TransferMeta;

        /// One incarnation of a CI's transport side: a bound listener with
        /// the event topic and the snapshot service.
        struct FakeCi {
            runtime: weida::Runtime,
            binding: weida::Binding,
            publisher: weida::Publisher,
        }

        impl FakeCi {
            async fn bind(port: u16, identity: weida::Identity, seq: u64) -> FakeCi {
                let runtime = weida::Runtime::new(weida::RuntimeConfig {
                    network: weida::Network::sim(&crate::transport::SIM),
                    ..weida::RuntimeConfig::default()
                })
                .expect("runtime");
                let listener = runtime.listener();
                let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                let binding = listener.bind_quic(addr, identity).await.expect("bind");
                let publisher = listener.publisher(EVENTS_PATH).expect("publisher");
                let replier = listener.replier(SNAPSHOT_PATH).expect("replier");
                tokio::spawn(async move {
                    while let Ok(mut request) = replier.accept().await {
                        drop(request.take_body());
                        let snapshot = Snapshot {
                            seq,
                            ..Snapshot::default()
                        };
                        let mut reply =
                            request.reply(TransferMeta::default()).await.expect("reply");
                        reply.write_all(&snapshot.encode()).await.expect("write");
                        reply.finish().expect("finish");
                    }
                });
                FakeCi {
                    runtime,
                    binding,
                    publisher,
                }
            }

            fn port(&self) -> u16 {
                self.binding.local_addr().port()
            }

            /// Publishes until the subscriber is there to receive: a subscription
            /// registered on a redialled connection lands a moment after the
            /// address reports `Connected`.
            async fn publish(&self, seq: u64) {
                let event = RuntimeEvent::Edge { seq, edge_id: 1 };
                for _ in 0..100 {
                    if self.publisher.subscriber_count() > 0 {
                        self.publisher
                            .publish(zeughaus_link::TOPIC_EDGE, event.encode())
                            .expect("publish");
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                panic!("no subscriber arrived");
            }

            /// Ends this incarnation the way a stopping CI does: every
            /// connection closed with a shutdown, then the socket released.
            async fn stop(self) {
                self.binding.close().await;
                self.runtime.shutdown().await;
            }
        }

        /// A CI that goes away and comes back under the same identity on the
        /// same port is redialled by weida, and this side's only work is to
        /// say `Lost` and fetch the snapshot the gap needs. No second dial
        /// happens here. It runs on the process's `SimNet` under a paused
        /// clock, and the process-wide client runtime binds to this test's
        /// reactor.
        #[tokio::test(start_paused = true)]
        async fn a_restarted_ci_is_redialled_by_weida_not_by_us() {
            use iced::futures::StreamExt;
            use weida::EndpointAddr;

            let identity = weida::Identity::generate_for(["127.0.0.1"]).expect("identity");
            let fingerprint = identity.fingerprint().expect("fingerprint");
            let first = FakeCi::bind(0, identity.clone(), 1).await;
            let port = first.port();
            let endpoint = Endpoint(
                EndpointAddr {
                    host: "127.0.0.1".to_owned(),
                    port: Some(port),
                    path: "/".to_owned(),
                    peer: Some(fingerprint),
                }
                .to_string(),
            );

            let mut traffic = std::pin::pin!(ci_events(endpoint));
            async fn next<T>(stream: &mut (impl Stream<Item = T> + Unpin)) -> T {
                tokio::time::timeout(Duration::from_secs(10), stream.next())
                    .await
                    .expect("an item within 10 s")
                    .expect("stream still open")
            }

            assert!(matches!(next(&mut traffic).await, Traffic::Snapshot(s) if s.seq == 1));
            first.publish(2).await;
            assert!(matches!(
                next(&mut traffic).await,
                Traffic::Event(RuntimeEvent::Edge { seq: 2, .. })
            ));

            first.stop().await;
            assert!(matches!(next(&mut traffic).await, Traffic::Lost));

            let second = FakeCi::bind(port, identity, 3).await;
            assert!(matches!(next(&mut traffic).await, Traffic::Snapshot(s) if s.seq == 3));
            second.publish(4).await;
            assert!(matches!(
                next(&mut traffic).await,
                Traffic::Event(RuntimeEvent::Edge { seq: 4, .. })
            ));
            second.stop().await;
            assert!(matches!(next(&mut traffic).await, Traffic::Lost));

            // A CI restarted with a fresh identity is a stranger to the
            // address: weida refuses it in the handshake and gives the address
            // up, and the stream ends rather than looping on the loss.
            // Bounded by the redial schedule, up to 4 s per attempt.
            let stranger = weida::Identity::generate_for(["127.0.0.1"]).expect("identity");
            let third = FakeCi::bind(port, stranger, 5).await;
            let ended = tokio::time::timeout(Duration::from_secs(30), traffic.next())
                .await
                .expect("the event stream ends within 30 s");
            assert!(ended.is_none(), "got {ended:?} from a stranger");
            third.stop().await;
        }
    }
}

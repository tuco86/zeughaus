//! What the editor knows about the runtimes executing its graphs: the values
//! and failures they reported, the video feeds they serve, and the particles
//! those deliveries leave on the wires.
//!
//! Every host user this editor reaches and every CI is one [`RunnerLink`].
//! A node's values come from the host link of its top-level graph, and a
//! link that moved or left takes only its own graphs' values with it.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use iced::Task;
#[cfg(not(target_arch = "wasm32"))]
use zeughaus_core::{EdgeId, Image, Ty};
use zeughaus_core::{NodeId, Value};

use super::App;
#[cfg(not(target_arch = "wasm32"))]
use super::node_view::{DISPLAY_SIZE, is_display};
#[cfg(not(target_arch = "wasm32"))]
use super::terminal::TermRef;
#[cfg(not(target_arch = "wasm32"))]
use crate::feed::{self, FeedKey, FeedSpec, FrameOrder};
#[cfg(not(target_arch = "wasm32"))]
use crate::graph_link;
#[cfg(not(target_arch = "wasm32"))]
use crate::message::Message;
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::{Endpoint, HostRoute, HostUser, Routing};
#[cfg(not(target_arch = "wasm32"))]
use crate::workspace::RunnerKey;

/// How fast a particle travels along its cable, in world units per second.
/// Fast enough to read as a message in flight, slow enough to be seen on a
/// short wire.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PARTICLE_SPEED: f32 = 240.0;

/// Activity entries kept per runner.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const ACTIVITY_KEPT: usize = 200;

/// How far a terminal's life has come.
#[cfg(not(target_arch = "wasm32"))]
fn activity_rank(state: zeughaus_link::ActivityState) -> u8 {
    match state {
        zeughaus_link::ActivityState::Running => 0,
        zeughaus_link::ActivityState::Exited => 1,
        zeughaus_link::ActivityState::Closed => 2,
    }
}

/// Shortest gap between two particles on one edge: at most ten per second. A
/// 30 Hz source would otherwise smear into a solid line, which says less than
/// countable dots do.
#[cfg(not(target_arch = "wasm32"))]
const PARTICLE_MIN_GAP: std::time::Duration = std::time::Duration::from_millis(100);

/// Most particles kept per edge. A born time whose distance is past the cable
/// simply is not drawn, so the cap only bounds the memory a fast edge holds.
#[cfg(not(target_arch = "wasm32"))]
const PARTICLES_PER_EDGE: usize = 32;

/// One live feed: the task reading it, what it was asked for, and the newest
/// frame it produced.
///
/// The handle aborts on drop, which makes the map entry the feed's whole
/// lifetime: removing it here stops the task, and a feed can therefore not
/// outlive the node that wanted it. One that did would keep receiving 33 MB
/// frames for a node nobody can see.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct LiveFeed {
    /// The tier this feed was opened with. A resize that snaps to the same
    /// ladder tier leaves it unchanged, which is what keeps a drag from
    /// restarting a video stream.
    tier: u32,
    /// The host link serving it: a link that moved or left ends its feeds.
    runner: RunnerKey,
    /// Which generation of this feed the task belongs to.
    epoch: u64,
    /// Newest frame accepted, with the order it arrived in.
    latest: Option<(FrameOrder, Image)>,
    _task: iced::task::Handle,
}

/// One connected host user or CI as this editor talks to it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct RunnerLink {
    /// How it is reached. A different one means every stream opened through
    /// the old one is stale.
    pub peer: Peer,
    /// What its section is called: the host's alias, or the CI's host.
    pub label: String,
    /// The task following its events. Aborts on drop.
    pub traffic: Option<iced::task::Handle>,
    /// Whether that subscription is live. Values on screen are last-known
    /// while it is not, which the status bar says.
    pub traffic_live: bool,
    /// Which subscription the traffic on screen came from, drawn from the
    /// editor-wide counter so a message names exactly one link.
    pub traffic_epoch: u64,
    /// The task holding this host's graphs: its document in, edits out.
    /// Aborts on drop.
    pub graph: Option<iced::task::Handle>,
    /// Which graph task the events on screen came from, drawn from the same
    /// counter as `traffic_epoch` so a message names exactly one link.
    pub graph_epoch: u64,
    /// Whether that task is attached. The graphs of this host are
    /// last-known while it is not, which the status bar says.
    pub graph_live: bool,
    /// Where this editor's edits for this host's graphs go. `None` until
    /// the graph task was started.
    pub edits: Option<graph_link::EditSender>,
    /// The task following what this host's terminals are doing. Aborts on
    /// drop.
    pub activity: Option<iced::task::Handle>,
    /// Which activity task the entries on screen came from.
    pub activity_epoch: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl RunnerLink {
    pub fn kind(&self) -> LinkKind {
        match self.peer {
            Peer::Host(_) => LinkKind::Host,
            Peer::Ci(_) => LinkKind::Ci,
        }
    }

    /// The route of a host link.
    pub fn route(&self) -> Option<&HostRoute> {
        match &self.peer {
            Peer::Host(route) => Some(route),
            Peer::Ci(_) => None,
        }
    }

    /// The pinned URL of a CI link.
    pub fn endpoint(&self) -> Option<&Endpoint> {
        match &self.peer {
            Peer::Ci(endpoint) => Some(endpoint),
            Peer::Host(_) => None,
        }
    }
}

/// Everything this editor knows about the runtimes executing its graphs.
///
/// One struct rather than a dozen fields on [`App`], because it is one
/// subject: a runtime that moved invalidates what it reported. A value, a
/// failure, a particle and a frame from a runner that is gone say nothing
/// about the one that replaced it.
///
/// The browser editor has no sync layer and therefore no runtime to hear:
/// what it reports stays empty, and the display code reads it either way
/// rather than through a second, value-less path.
#[derive(Default)]
pub(super) struct RuntimeView {
    /// The runtime's values as last reported, per node and pin. Kept by node
    /// rather than by wire because a value can arrive before the node it
    /// belongs to -- and because this window computes nothing itself, so what
    /// the runtime said is the whole of what it can draw.
    pub remote_outputs: HashMap<NodeId, HashMap<String, Value>>,
    /// Why each node is failing, as last reported by the runtime. The only
    /// path a failure has to this window: the process that ran the node is not
    /// the one drawing it.
    pub remote_errors: HashMap<NodeId, String>,
    /// Every host link and CI link, by its section key.
    #[cfg(not(target_arch = "wasm32"))]
    pub links: BTreeMap<RunnerKey, RunnerLink>,
    /// Hands out the epochs of event subscriptions and mux attachments, one
    /// counter for both so a queued message names exactly one of them.
    #[cfg(not(target_arch = "wasm32"))]
    pub next_epoch: u64,
    /// Live video feeds, keyed by the source pin they carry rather than by the
    /// Display node drawing it: two nodes watching one pin need the same
    /// frame, so they share one feed.
    #[cfg(not(target_arch = "wasm32"))]
    pub feeds: HashMap<FeedKey, LiveFeed>,
    /// Hands out feed generations. A replaced feed numbers its frames from
    /// scratch, so the epoch -- not the sequence -- is what keeps a frame
    /// still in flight from the old one out of the new one.
    #[cfg(not(target_arch = "wasm32"))]
    pub feed_epoch: u64,
    /// Frames accepted since startup, for the status bar. A feed count alone
    /// cannot be told from a stall; a number that climbs can.
    #[cfg(not(target_arch = "wasm32"))]
    pub frames_received: u64,
    /// The newest sequence applied per (node, pin). See
    /// [`App::accept_output_seq`].
    #[cfg(not(target_arch = "wasm32"))]
    pub output_seq: HashMap<(NodeId, String), u64>,
    /// The newest sequence applied per node. Same guard as the outputs: the
    /// error topic is its own stream, so a stale report can arrive last.
    #[cfg(not(target_arch = "wasm32"))]
    pub error_seq: HashMap<NodeId, u64>,
    /// When each in-flight particle was born, per edge. One per delivered
    /// value, which is why an unchanged value still animates: traffic, not
    /// state.
    #[cfg(not(target_arch = "wasm32"))]
    pub particles: HashMap<EdgeId, std::collections::VecDeque<iced::time::Instant>>,
    /// The newest sequence applied per refused setting. Its own guard, keyed
    /// by (node, setting): a refusal is about one setting, so one setting's
    /// late report must not silence another's.
    #[cfg(not(target_arch = "wasm32"))]
    pub rejection_seq: HashMap<(NodeId, String), u64>,
    /// Which runner last reported something about a node. A report can
    /// arrive before the node or its graph, so the node's graph
    /// cannot say whose report it was; this can, when that runner goes.
    #[cfg(not(target_arch = "wasm32"))]
    pub reported_by: HashMap<NodeId, RunnerKey>,
    /// Which runner last reported a delivery on an edge, for the same reason.
    #[cfg(not(target_arch = "wasm32"))]
    pub edge_reported_by: HashMap<EdgeId, RunnerKey>,
    /// Each runner's terminals as `/activity` and its events said, newest
    /// first, at most [`ACTIVITY_KEPT`].
    #[cfg(not(target_arch = "wasm32"))]
    pub activity: BTreeMap<RunnerKey, Vec<zeughaus_link::ActivityEntry>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl RuntimeView {
    /// Every live terminal of every runner whose omp agent reports a status.
    pub(super) fn agents(
        &self,
    ) -> impl Iterator<Item = (&RunnerKey, &zeughaus_link::ActivityEntry)> {
        self.activity.iter().flat_map(|(key, entries)| {
            entries
                .iter()
                .filter(|e| e.state != zeughaus_link::ActivityState::Closed && e.agent.is_some())
                .map(move |e| (key, e))
        })
    }
}

impl App {
    /// Applies what the runtime reported: values, their absence, and the edges
    /// a value crossed; a CI alert goes to the desktop.
    ///
    /// This is the only way a value ever reaches the editor -- it computes
    /// nothing itself -- and the only place particles are born.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apply_traffic(
        &mut self,
        epoch: u64,
        traffic: crate::feed::Traffic,
    ) -> Task<Message> {
        use crate::feed::Traffic;
        use zeughaus_link::RuntimeEvent;

        // A task that has been replaced may still have messages queued: its
        // snapshot would clear the values the current runtime just delivered.
        // The epoch is which subscription asked for them, and so which runner.
        let Some(key) = self
            .runtime
            .links
            .iter()
            .find(|(_, link)| link.traffic_epoch == epoch)
            .map(|(key, _)| key.clone())
        else {
            return Task::none();
        };
        match traffic {
            Traffic::Snapshot(snapshot) => {
                // The whole set replaces the whole set this runner reported:
                // a pin the snapshot does not name produced nothing, which is
                // what the editor dims, and a node it does not name is not
                // failing. Another runner's graphs are not its to clear.
                self.forget_runner_values(&key, false);
                for row in snapshot.errors {
                    let node = NodeId(row.node_id);
                    self.runtime.reported_by.insert(node, key.clone());
                    self.runtime.error_seq.insert(node, snapshot.seq);
                    self.runtime.remote_errors.insert(node, row.message);
                }
                for row in snapshot.rejections {
                    let node = NodeId(row.node_id);
                    self.runtime.reported_by.insert(node, key.clone());
                    self.runtime
                        .rejection_seq
                        .insert((node, row.key.clone()), snapshot.seq);
                    self.setting_errors
                        .entry(node)
                        .or_default()
                        .insert(row.key, row.message);
                }
                for row in snapshot.outputs {
                    let Some(value) = zeughaus_core::decode_scalar(&row.ty, &row.value) else {
                        continue;
                    };
                    let node = NodeId(row.node_id);
                    self.runtime.reported_by.insert(node, key.clone());
                    self.runtime
                        .output_seq
                        .insert((node, row.pin.clone()), snapshot.seq);
                    self.runtime
                        .remote_outputs
                        .entry(node)
                        .or_default()
                        .insert(row.pin, value);
                }
                if let Some(link) = self.runtime.links.get_mut(&key) {
                    link.traffic_live = true;
                }
                self.update_display_values();
                // Events missed during a gap are not replayed, so the CI views
                // ask for what they show again.
                return self.resync_ci(&key);
            }
            Traffic::Event(RuntimeEvent::Output {
                seq,
                node_id,
                pin,
                ty,
                value,
            }) => {
                let node = NodeId(node_id);
                if !self.accept_output_seq(node, &pin, seq) {
                    return Task::none();
                }
                let Some(value) = zeughaus_core::decode_scalar(&ty, &value) else {
                    return Task::none();
                };
                self.runtime.reported_by.insert(node, key.clone());
                self.runtime
                    .remote_outputs
                    .entry(node)
                    .or_default()
                    .insert(pin, value);
                self.reapply_remote_outputs(node);
            }
            Traffic::Event(RuntimeEvent::OutputCleared { seq, node_id, pin }) => {
                let node = NodeId(node_id);
                if !self.accept_output_seq(node, &pin, seq) {
                    return Task::none();
                }
                self.runtime.reported_by.insert(node, key.clone());
                if let Some(pins) = self.runtime.remote_outputs.get_mut(&node) {
                    pins.remove(&pin);
                }
                self.reapply_remote_outputs(node);
            }
            Traffic::Event(RuntimeEvent::Edge { edge_id, .. }) => {
                let now = iced::time::Instant::now();
                self.runtime
                    .edge_reported_by
                    .insert(EdgeId(edge_id), key.clone());
                let particles = self.runtime.particles.entry(EdgeId(edge_id)).or_default();
                // A 30 Hz source would otherwise smear into a solid line, which
                // says less than a countable dot does.
                let too_soon = particles
                    .back()
                    .is_some_and(|born| now.duration_since(*born) < PARTICLE_MIN_GAP);
                if !too_soon {
                    particles.push_back(now);
                }
                while particles.len() > PARTICLES_PER_EDGE {
                    particles.pop_front();
                }
            }
            Traffic::Event(RuntimeEvent::NodeError {
                seq,
                node_id,
                message,
            }) => {
                let node = NodeId(node_id);
                if self.accept_error_seq(node, seq) {
                    self.runtime.reported_by.insert(node, key.clone());
                    self.runtime.remote_errors.insert(node, message);
                }
            }
            Traffic::Event(RuntimeEvent::NodeErrorCleared { seq, node_id }) => {
                let node = NodeId(node_id);
                if self.accept_error_seq(node, seq) {
                    self.runtime.reported_by.insert(node, key.clone());
                    self.runtime.remote_errors.remove(&node);
                }
            }
            // A refused setting is not a failed run, so it goes where the
            // reason belongs -- under the field -- and raises none of the
            // alarm a failure raises: no red border, no status-bar ERROR.
            Traffic::Event(RuntimeEvent::SettingRejected {
                seq,
                node_id,
                key: setting,
                message,
            }) => {
                let node = NodeId(node_id);
                if self.accept_rejection_seq(node, &setting, seq) {
                    self.runtime.reported_by.insert(node, key.clone());
                    self.setting_errors
                        .entry(node)
                        .or_default()
                        .insert(setting, message);
                }
            }
            Traffic::Event(RuntimeEvent::SettingAccepted {
                seq,
                node_id,
                key: setting,
            }) => {
                let node = NodeId(node_id);
                if self.accept_rejection_seq(node, &setting, seq) {
                    self.runtime.reported_by.insert(node, key.clone());
                    self.record_setting_error(node, &setting, None);
                }
            }
            // Not state: nothing to keep, and the window being focused is
            // no reason to hold it back, since nothing on screen says it.
            Traffic::Event(RuntimeEvent::Alert { title, body, .. }) => {
                let notice = format!("alert:{}:{title}", key.as_str());
                self.raise(
                    Some(notice),
                    crate::notices::Severity::Error,
                    title,
                    body,
                    true,
                    Some(crate::message::NoticeTarget::CiPage(
                        super::PageView::Overview,
                    )),
                );
            }
            // Not state either: the CI views ask the runner for the pipeline.
            Traffic::Event(RuntimeEvent::CiPipeline {
                repo,
                channel,
                number,
                ..
            }) => {
                return self.apply_ci_event(&key, repo, channel, number);
            }
            // A plan or proposal of a repository changed: its Plans tab asks
            // for the documents again.
            Traffic::Event(RuntimeEvent::CiDocs { repo, .. }) => {
                return self.apply_ci_docs_event(&key, repo);
            }
            // A session of the CI changed: the overview lists them.
            Traffic::Event(RuntimeEvent::CiSessions { .. }) => {
                return self.apply_ci_sessions_event(&key);
            }
            Traffic::Event(RuntimeEvent::Activity { entry, .. }) => {
                self.apply_activity_entry(&key, entry);
            }
            Traffic::Lost => {
                if let Some(link) = self.runtime.links.get_mut(&key) {
                    link.traffic_live = false;
                }
                // Values stay on screen as last-known, because the status bar
                // says so and a number nobody claims is still the last one
                // anybody claimed. An error is not like that: it is a claim
                // about a run, made by a process that is no longer there to
                // make it, and a red border with nothing behind it is worse
                // than none. Same for a refusal.
                self.forget_runner_values(&key, true);
            }
        }
        Task::none()
    }

    /// One terminal's activity changed. Entries travel on streams of their
    /// own and may arrive out of order; a terminal only ever moves from
    /// running to exited to closed, so an older state never replaces a newer
    /// one, and an agent's statuses are ordered by its own clock.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apply_activity_entry(
        &mut self,
        key: &RunnerKey,
        entry: zeughaus_link::ActivityEntry,
    ) {
        let entries = self.runtime.activity.entry(key.clone()).or_default();
        let mut held_agent = None;
        if let Some(held) = entries.iter().find(|e| e.terminal == entry.terminal) {
            let (held_rank, rank) = (activity_rank(held.state), activity_rank(entry.state));
            let older_agent = matches!((&held.agent, &entry.agent),
                (Some(held), Some(new)) if new.at < held.at);
            if held_rank > rank || (held_rank == rank && older_agent) {
                return;
            }
            held_agent = held.agent.as_ref().map(|a| a.state);
        }
        entries.retain(|e| e.terminal != entry.terminal);
        entries.insert(0, entry.clone());
        entries.truncate(ACTIVITY_KEPT);
        self.agent_notice(key, held_agent, &entry);
        self.rebuild_palette();
    }

    /// What a host link's `/activity` task said: the whole list, which
    /// replaces what was held, or one entry's change.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apply_activity(
        &mut self,
        epoch: u64,
        update: zeughaus_link::activity::ActivityUpdate,
    ) {
        let Some(key) = self
            .runtime
            .links
            .iter()
            .find(|(_, link)| link.activity.is_some() && link.activity_epoch == epoch)
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        let mut entries = match update {
            zeughaus_link::activity::ActivityUpdate::Entry(entry) => {
                return self.apply_activity_entry(&key, entry);
            }
            zeughaus_link::activity::ActivityUpdate::Full(entries) => entries,
        };
        entries.truncate(ACTIVITY_KEPT);
        let old = self
            .runtime
            .activity
            .insert(key.clone(), entries.clone())
            .unwrap_or_default();
        for entry in &entries {
            let held = old
                .iter()
                .find(|e| e.terminal == entry.terminal)
                .and_then(|e| e.agent.as_ref().map(|a| a.state));
            self.agent_notice(&key, held, entry);
        }
        // A terminal the list no longer names is gone.
        for gone in old
            .into_iter()
            .filter(|o| !entries.iter().any(|e| e.terminal == o.terminal))
        {
            let closed = zeughaus_link::ActivityEntry {
                state: zeughaus_link::ActivityState::Closed,
                ..gone
            };
            self.agent_notice(&key, None, &closed);
        }
        self.rebuild_palette();
    }

    /// Forgets what `runner` reported about the nodes of its graphs, and
    /// about any node it reported on before that node's graph was known:
    /// their failures and refused settings, and unless `claims_only`, their
    /// values, sequences and the particles on their wires too.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn forget_runner_values(&mut self, runner: &RunnerKey, claims_only: bool) {
        let mut owned: std::collections::HashSet<NodeId> = self
            .nodes
            .keys()
            .copied()
            .filter(|id| self.runner_of(*id) == Some(runner.as_str()))
            .collect();
        owned.extend(
            self.runtime
                .reported_by
                .iter()
                .filter(|(_, by)| *by == runner)
                .map(|(id, _)| *id),
        );
        let runtime = &mut self.runtime;
        runtime.remote_errors.retain(|id, _| !owned.contains(id));
        runtime.error_seq.retain(|id, _| !owned.contains(id));
        runtime
            .rejection_seq
            .retain(|(id, _), _| !owned.contains(id));
        self.setting_errors.retain(|id, _| !owned.contains(id));
        if claims_only {
            return;
        }
        runtime.remote_outputs.retain(|id, _| !owned.contains(id));
        runtime.output_seq.retain(|(id, _), _| !owned.contains(id));
        for edge in self.edges.iter().filter(|e| owned.contains(&e.from_node)) {
            runtime.particles.remove(&edge.id);
        }
        runtime.edge_reported_by.retain(|edge, by| {
            let reported = by == runner;
            if reported {
                runtime.particles.remove(edge);
            }
            !reported
        });
        runtime.reported_by.retain(|id, _| !owned.contains(id));
    }

    /// Whether this report is newer than what was already applied for that pin.
    ///
    /// Pub/Sub messages travel on separate QUIC streams and the snapshot is
    /// fetched concurrently, so an older message can arrive last. Storing the
    /// sequence per pin is what keeps it from overwriting a fresh value.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn accept_output_seq(&mut self, node: NodeId, pin: &str, seq: u64) -> bool {
        let key = (node, pin.to_owned());
        if self
            .runtime
            .output_seq
            .get(&key)
            .is_some_and(|seen| *seen >= seq)
        {
            return false;
        }
        self.runtime.output_seq.insert(key, seq);
        true
    }

    /// The same guard for the error topic, keyed by node: an error report is
    /// about a whole run, not about one pin.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn accept_error_seq(&mut self, node: NodeId, seq: u64) -> bool {
        if self
            .runtime
            .error_seq
            .get(&node)
            .is_some_and(|seen| *seen >= seq)
        {
            return false;
        }
        self.runtime.error_seq.insert(node, seq);
        true
    }

    /// The same guard for a refused setting, keyed by node and setting: a
    /// refusal is about one setting, and two settings refused in one pass are
    /// two independent reports.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn accept_rejection_seq(&mut self, node: NodeId, key: &str, seq: u64) -> bool {
        let key = (node, key.to_owned());
        if self
            .runtime
            .rejection_seq
            .get(&key)
            .is_some_and(|seen| *seen >= seq)
        {
            return false;
        }
        self.runtime.rejection_seq.insert(key, seq);
        true
    }

    /// Why a node is failing, as the runtime reported it.
    ///
    /// The process that RAN the node is the only one that can know why it
    /// failed, and it is never this one: an editor that hears no runtime shows
    /// no failures.
    pub(super) fn node_error(&self, node: NodeId) -> Option<&str> {
        self.runtime.remote_errors.get(&node).map(String::as_str)
    }

    /// Every failing node with its message, in node order so the status bar
    /// does not name a different one on every redraw.
    pub(super) fn failing_nodes(&self) -> Vec<(NodeId, &str)> {
        let mut failing: Vec<(NodeId, &str)> = self
            .node_order
            .iter()
            .filter_map(|id| self.node_error(*id).map(|message| (*id, message)))
            .collect();
        failing.sort_by_key(|(id, _)| *id);
        failing
    }

    /// Redraws what one node's newly reported values change.
    ///
    /// A node that has not arrived yet is remembered anyway: the value is
    /// in the map, and it is drawn as soon as `apply_node_upsert` creates the
    /// node.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn reapply_remote_outputs(&mut self, node: NodeId) {
        if !self.nodes.contains_key(&node) {
            return;
        }
        self.update_displays_from(node);
    }

    /// Brings the host and CI links, their event subscriptions, workspaces
    /// and activity, and the live feeds in line with what the graph and the
    /// lists of hosts and CIs now say.
    ///
    /// The one place anything is dialled, called after everything that can
    /// change the answer: a Display node's wire, its size, its existence, a
    /// graph reload, or which hosts and CIs there are. A feed that is still
    /// wanted with the same request is left running -- restarting a video
    /// stream because the editor redrew would be a stutter the user can see.
    ///
    /// Stopping is by removal: every task handle aborts on drop.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn reconcile_runtime(&mut self) -> Task<Message> {
        let hosts = self.known_hosts();
        let mut tasks = vec![self.ask_users(&hosts)];
        let announced = announced_peers(&hosts, &self.ci_urls, &self.routing);
        self.local_host = self.routing.local().and_then(|local| {
            announced
                .iter()
                .find(|a| {
                    matches!(&a.peer, Peer::Host(route) if route.host.fingerprint == local.fingerprint)
                })
                .map(|a| a.key.clone())
        });
        // A link that left takes its values, its terminals and its section
        // with it; its graphs show as not running.
        let gone: Vec<RunnerKey> = self
            .runtime
            .links
            .keys()
            .filter(|key| !announced.iter().any(|a| &a.key == *key))
            .cloned()
            .collect();
        for key in &gone {
            self.runtime.links.remove(key);
            self.runtime.activity.remove(key);
            self.forget_runner_values(key, false);
            self.forget_runner_graphs(key);
            self.mux.remove(key);
            self.terms
                .retain(|term, _| !matches!(term, TermRef::Host(host, _) if host == key));
            self.workspace.remove_section(key);
        }
        // Links whose route changed: every stream opened through the old
        // one is stale.
        let mut moved: Vec<RunnerKey> = Vec::new();
        for peer in announced {
            let host = matches!(peer.peer, Peer::Host(_));
            if host {
                self.workspace
                    .ensure_runner(peer.key.clone(), peer.label.clone());
            }
            let (restart_traffic, changed) = match self.runtime.links.get_mut(&peer.key) {
                Some(link) => {
                    link.label = peer.label;
                    let changed = link.peer != peer.peer;
                    if changed {
                        link.peer = peer.peer;
                    }
                    // Also restarted when the route is unchanged but no task
                    // is running: the subscription is what carries every
                    // value, so a missing one is not something to wait out.
                    (changed || link.traffic.is_none(), changed)
                }
                None => {
                    self.runtime.links.insert(
                        peer.key.clone(),
                        RunnerLink {
                            peer: peer.peer,
                            label: peer.label,
                            traffic: None,
                            traffic_live: false,
                            traffic_epoch: 0,
                            graph: None,
                            graph_epoch: 0,
                            graph_live: false,
                            edits: None,
                            activity: None,
                            activity_epoch: 0,
                        },
                    );
                    (true, true)
                }
            };
            if changed {
                moved.push(peer.key.clone());
            }
            if restart_traffic {
                tasks.push(self.restart_traffic(&peer.key));
            }
            // A CI holds no graph, no workspace and no terminals.
            if !host {
                continue;
            }
            let (graph_missing, activity_missing) = self
                .runtime
                .links
                .get(&peer.key)
                .map_or((true, true), |link| {
                    (link.graph.is_none(), link.activity.is_none())
                });
            if changed || graph_missing {
                tasks.push(self.restart_graph(&peer.key));
            }
            if changed || activity_missing {
                tasks.push(self.restart_activity(&peer.key));
            }
            // The workspace and the terminals' views hang off the same route
            // and are replaced by the same rule.
            if changed {
                self.terms
                    .retain(|term, _| !matches!(term, TermRef::Host(host, _) if *host == peer.key));
            }
            if changed || !self.mux.contains_key(&peer.key) {
                tasks.push(self.restart_mux(&peer.key));
            }
        }
        if !gone.is_empty() || !moved.is_empty() {
            self.update_display_values();
            self.rebuild_palette();
        }
        let wanted = self.wanted_feeds();
        // A feed's request is fixed for its lifetime, so a new tier is a new
        // feed rather than a renegotiation; and a feed of a link that moved
        // reads a dead stream.
        let lost = self.retain_feeds(|key, live| {
            !moved.contains(&live.runner)
                && wanted
                    .get(key)
                    .is_some_and(|(tier, runner)| *tier == live.tier && *runner == live.runner)
        });
        if lost {
            self.update_display_values();
        }
        for (key, (tier, runner)) in wanted {
            if self.runtime.feeds.contains_key(&key) {
                continue;
            }
            let Some(route) = self
                .runtime
                .links
                .get(&runner)
                .and_then(|link| link.route())
                .cloned()
            else {
                continue;
            };
            self.runtime.feed_epoch += 1;
            let epoch = self.runtime.feed_epoch;
            let spec = FeedSpec {
                route,
                key: key.clone(),
                epoch,
                tier,
            };
            let (task, handle) = Task::run(feed::frames(spec), Message::FeedFrame).abortable();
            self.runtime.feeds.insert(
                key,
                LiveFeed {
                    tier,
                    runner,
                    epoch,
                    latest: None,
                    _task: handle.abort_on_drop(),
                },
            );
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    /// Every host this editor knows: its own machine's, those the CIs list
    /// and the remotes, with the user its link reaches there once known --
    /// on this machine the user this editor runs as.
    #[cfg(not(target_arch = "wasm32"))]
    fn known_hosts(&self) -> Vec<KnownHost> {
        let mut hosts: Vec<KnownHost> = Vec::new();
        let mut add =
            |fingerprint: String, alias: &str, user: Option<String>, ask: bool| match hosts
                .iter_mut()
                .find(|h| h.fingerprint == fingerprint)
            {
                Some(known) => known.ask |= ask && known.user.is_none(),
                None => hosts.push(KnownHost {
                    fingerprint,
                    alias: alias.to_owned(),
                    user,
                    ask,
                }),
            };
        if let Some(local) = self.routing.local() {
            let user = self.own_user.clone();
            let ask = user.is_none();
            add(local.fingerprint.clone(), &local.alias, user, ask);
        }
        // A host the CIs list is asked once it can be reached at all: parked
        // at one of them, or announcing an address to dial.
        for host in &self.directory {
            let reachable = !host.ci.is_empty() || !host.addresses.is_empty();
            add(host.fingerprint.clone(), &host.alias, None, reachable);
        }
        for url in self.routing.remotes() {
            let Ok(addr) = weida::EndpointAddr::parse(url) else {
                continue;
            };
            let Some(fingerprint) = addr.peer.map(|fp| fp.to_string()) else {
                continue;
            };
            add(fingerprint, &addr.host, None, true);
        }
        for host in &mut hosts {
            if host.user.is_none() {
                host.user = self.host_users.get(&host.fingerprint).cloned();
            }
        }
        hosts
    }

    /// Asks each host whose user is not known yet whose workspace it opens
    /// for this editor, one question per host at a time; a host that is no
    /// longer listed or whose user arrived is not asked any more.
    #[cfg(not(target_arch = "wasm32"))]
    fn ask_users(&mut self, hosts: &[KnownHost]) -> Task<Message> {
        self.user_asks.retain(|fingerprint, _| {
            hosts
                .iter()
                .any(|h| h.fingerprint == *fingerprint && h.user.is_none() && h.ask)
        });
        let mut tasks = Vec::new();
        for host in hosts.iter().filter(|h| h.user.is_none() && h.ask) {
            if self.user_asks.contains_key(&host.fingerprint) {
                continue;
            }
            let fingerprint = host.fingerprint.clone();
            let asked = crate::mux::user_of(Arc::clone(&self.routing), fingerprint.clone());
            let (task, handle) =
                Task::perform(asked, move |user| Message::HostUser(fingerprint, user)).abortable();
            self.user_asks
                .insert(host.fingerprint.clone(), handle.abort_on_drop());
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    /// A host said whose workspace it opens for this editor: the user its
    /// link reaches, which is linked now.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn host_user_learned(&mut self, fingerprint: String, user: String) -> Task<Message> {
        self.user_asks.remove(&fingerprint);
        self.host_users.insert(fingerprint, user);
        self.reconcile_runtime()
    }

    /// Replaces one link's event subscription. Whatever it reported is
    /// forgotten: the next snapshot is what replaces it.
    #[cfg(not(target_arch = "wasm32"))]
    fn restart_traffic(&mut self, key: &RunnerKey) -> Task<Message> {
        self.runtime.next_epoch += 1;
        let epoch = self.runtime.next_epoch;
        let Some(link) = self.runtime.links.get_mut(key) else {
            return Task::none();
        };
        // Anything the aborted task still has queued belongs to the
        // subscription that is being replaced.
        link.traffic = None;
        link.traffic_live = false;
        link.traffic_epoch = epoch;
        let traffic = match &link.peer {
            Peer::Host(route) => Task::run(feed::events(route.clone()), move |traffic| {
                Message::Traffic(epoch, traffic)
            }),
            Peer::Ci(endpoint) => Task::run(feed::ci_events(endpoint.clone()), move |traffic| {
                Message::Traffic(epoch, traffic)
            }),
        };
        let (task, handle) = traffic.abortable();
        link.traffic = Some(handle.abort_on_drop());
        self.forget_runner_values(key, false);
        self.update_display_values();
        task
    }

    /// Replaces one host link's graph task. A fresh channel takes over the
    /// edits: what the old task still held is about a document the new
    /// attach replaces.
    #[cfg(not(target_arch = "wasm32"))]
    fn restart_graph(&mut self, key: &RunnerKey) -> Task<Message> {
        self.runtime.next_epoch += 1;
        let epoch = self.runtime.next_epoch;
        let Some(link) = self.runtime.links.get_mut(key) else {
            return Task::none();
        };
        let Some(route) = link.route().cloned() else {
            return Task::none();
        };
        let (sender, receiver) = iced::futures::channel::mpsc::unbounded();
        link.edits = Some(sender);
        link.graph_live = false;
        link.graph_epoch = epoch;
        let owner = key.clone();
        let (task, handle) = Task::run(graph_link::attach(route, receiver), move |event| {
            Message::Graph(owner.clone(), epoch, event)
        })
        .abortable();
        link.graph = Some(handle.abort_on_drop());
        task
    }

    /// Replaces one host link's activity task; its first answer is the whole
    /// list, which replaces what was held.
    #[cfg(not(target_arch = "wasm32"))]
    fn restart_activity(&mut self, key: &RunnerKey) -> Task<Message> {
        self.runtime.next_epoch += 1;
        let epoch = self.runtime.next_epoch;
        let Some(link) = self.runtime.links.get_mut(key) else {
            return Task::none();
        };
        let Some(route) = link.route().cloned() else {
            return Task::none();
        };
        link.activity_epoch = epoch;
        let (task, handle) = Task::run(feed::activity(route), move |update| {
            Message::Activity(epoch, update)
        })
        .abortable();
        link.activity = Some(handle.abort_on_drop());
        task
    }

    /// The link a node's values, presses and feeds go through: its graph's
    /// runner, while that runner is connected.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn link_of(&self, node: NodeId) -> Option<(RunnerKey, &RunnerLink)> {
        let key = RunnerKey::new(self.runner_of(node)?);
        let link = self.runtime.links.get(&key)?;
        Some((key, link))
    }

    /// Which feeds the graph asks for, and at what ladder tier.
    ///
    /// Only image-typed source pins: a scalar already arrives as a runtime
    /// event, and streaming it as frames as well would be a second, slower
    /// path to the same number.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn wanted_feeds(&self) -> HashMap<FeedKey, (u32, RunnerKey)> {
        let frame_ty = Ty::of::<Image>();
        let mut wanted: HashMap<FeedKey, (u32, RunnerKey)> = HashMap::new();
        for (id, node) in &self.nodes {
            if !is_display(&node.type_id) {
                continue;
            }
            // A Display node has exactly one input, so its single incoming edge
            // names the pin it draws.
            let Some(edge) = self.edges.iter().find(|e| e.to_node == *id) else {
                continue;
            };
            let carries_frame = self
                .nodes
                .get(&edge.from_node)
                .and_then(|src| src.pin_defs.iter().find(|p| p.name == edge.from_pin.0))
                .is_some_and(|p| p.ty == frame_ty);
            if !carries_frame {
                continue;
            }
            // Served by the runner of the source's graph, and by nobody while
            // that runner is not connected.
            let Some((runner, _)) = self.link_of(edge.from_node) else {
                continue;
            };
            // Sized by what the node body draws, not by the frame's native size:
            // the runtime holds the frame, so it is the side that can cheaply
            // produce the half megabyte a preview needs instead of shipping
            // 33 MB for it.
            let tier =
                feed::requested_tier(self.node_sizes.get(id).copied().unwrap_or(DISPLAY_SIZE));
            let key = FeedKey {
                node_id: edge.from_node.0,
                pin: Arc::clone(&edge.from_pin.0),
            };
            wanted
                .entry(key)
                .and_modify(|(shared, _)| *shared = feed::widen(*shared, tier))
                .or_insert((tier, runner));
        }
        wanted
    }

    /// Drops every feed `keep` rejects, returning whether any of them was
    /// showing a frame -- that frame just left the screen, so the caller has to
    /// rebuild the display values.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn retain_feeds(
        &mut self,
        mut keep: impl FnMut(&FeedKey, &LiveFeed) -> bool,
    ) -> bool {
        let mut lost = false;
        self.runtime.feeds.retain(|key, live| {
            let stay = keep(key, live);
            lost |= !stay && live.latest.is_some();
            stay
        });
        lost
    }

    /// The frame a Display node currently shows, if a feed is delivering one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn feed_frame(&self, node_id: NodeId) -> Option<&Image> {
        if self.runtime.feeds.is_empty() {
            return None;
        }
        if !self
            .nodes
            .get(&node_id)
            .is_some_and(|n| is_display(&n.type_id))
        {
            return None;
        }
        let edge = self.edges.iter().find(|e| e.to_node == node_id)?;
        let key = FeedKey {
            node_id: edge.from_node.0,
            pin: Arc::clone(&edge.from_pin.0),
        };
        self.runtime
            .feeds
            .get(&key)?
            .latest
            .as_ref()
            .map(|(_, image)| image)
    }

    /// Adopts a frame from a feed, if it is still the frame to show.
    ///
    /// Two are refused: one from a superseded generation (a resize or a
    /// reconnect opened a new feed, whose numbering restarts, so the epoch is
    /// what separates them), and one whose sequence is not newer than what is
    /// already on screen.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apply_feed_frame(&mut self, frame: crate::feed::Frame) {
        let Some(live) = self.runtime.feeds.get_mut(&frame.key) else {
            return;
        };
        if live.epoch != frame.epoch {
            return;
        }
        let image = frame.image.clone();
        live.latest = Some((frame.order, frame.image));
        self.runtime.frames_received += 1;

        // Only the nodes drawing this feed change, so the whole display map is
        // not rebuilt: at 30 frames a second that would re-render every other
        // node's value text 30 times a second for nothing.
        let drawing: Vec<NodeId> = self
            .edges
            .iter()
            .filter(|e| e.from_node.0 == frame.key.node_id && e.from_pin.0 == frame.key.pin)
            .map(|e| e.to_node)
            .filter(|id| self.nodes.get(id).is_some_and(|n| is_display(&n.type_id)))
            .collect();
        for id in drawing {
            let display = self.frame_display(id, &image);
            self.display_values.insert(id, display);
        }
    }

    /// The status bar's error text: one failing node's message, plus a count
    /// when several failed. Empty while every node is fine.
    pub(super) fn node_error_summary(&self) -> String {
        let failing = self.failing_nodes();
        let Some((id, message)) = failing.first() else {
            return String::new();
        };
        let name = self
            .nodes
            .get(id)
            .map_or("node", |n| n.display_name.as_str());
        match failing.len() - 1 {
            0 => format!("{name}: {message}"),
            more => format!("{name}: {message} (+{more} more)"),
        }
    }
}

/// What a link reaches.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkKind {
    /// A user of a host: graphs, terminals, a workspace.
    Host,
    /// Serves pipelines and transcripts; has no graph and no workspace.
    Ci,
}

/// How a link is reached.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Peer {
    Host(HostRoute),
    Ci(Endpoint),
}

/// A host as this editor's lists name it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct KnownHost {
    fingerprint: String,
    alias: String,
    /// The user its link reaches; `None` until known.
    user: Option<String>,
    /// Whether to ask it whose workspace it opens for this editor: it can
    /// be reached at all.
    ask: bool,
}

/// One link as the editor's lists name it.
#[cfg(not(target_arch = "wasm32"))]
struct Announced {
    key: RunnerKey,
    peer: Peer,
    label: String,
}

/// The links the lists name: one per host user known, keyed by
/// [`HostUser::key`] and labelled by the host's alias -- `alias/user` when
/// two users of one host are linked, and with the first eight hex digits of
/// the key when two hosts share an alias -- then one per CI URL, keyed by
/// the fingerprint it pins. A CI URL without a pinned fingerprint cannot be
/// told apart from another CI and is skipped; two URLs with one fingerprint
/// are one CI, the first.
#[cfg(not(target_arch = "wasm32"))]
fn announced_peers(
    hosts: &[KnownHost],
    ci_urls: &[String],
    routing: &Arc<Routing>,
) -> Vec<Announced> {
    let linked: Vec<(&KnownHost, &String)> = hosts
        .iter()
        .filter_map(|host| Some((host, host.user.as_ref()?)))
        .collect();
    let mut peers: Vec<Announced> = linked
        .iter()
        .map(|(host, user)| {
            let same_host = linked
                .iter()
                .filter(|(other, _)| other.fingerprint == host.fingerprint)
                .count()
                > 1;
            let same_alias = linked.iter().any(|(other, _)| {
                other.alias == host.alias && other.fingerprint != host.fingerprint
            });
            let mut label = host.alias.clone();
            if same_alias {
                let fp = host.fingerprint.as_str();
                label = format!("{label} {}", fp.get(7..15).unwrap_or(fp));
            }
            if same_host {
                label = format!("{label}/{user}");
            }
            let host = HostUser {
                fingerprint: host.fingerprint.clone(),
                user: (*user).clone(),
            };
            Announced {
                key: host.key(),
                peer: Peer::Host(HostRoute {
                    routing: Arc::clone(routing),
                    host,
                }),
                label,
            }
        })
        .collect();
    let mut cis: Vec<(Announced, weida::EndpointAddr)> = Vec::new();
    for url in ci_urls {
        let Ok(addr) = weida::EndpointAddr::parse(url) else {
            continue;
        };
        let Some(fingerprint) = addr.peer.as_ref().map(|fp| fp.to_string()) else {
            continue;
        };
        if cis.iter().any(|(a, _)| a.key.as_str() == fingerprint) {
            continue;
        }
        cis.push((
            Announced {
                key: RunnerKey::new(&fingerprint),
                peer: Peer::Ci(Endpoint(url.clone())),
                label: String::new(),
            },
            addr,
        ));
    }
    // The host names a CI; two CIs on one host are told apart by their port,
    // and without one by the first eight hex digits of the key. A CI's
    // section says `CI` already.
    let labels: Vec<String> = cis
        .iter()
        .map(|(announced, addr)| {
            let shared = cis
                .iter()
                .filter(|(_, other)| other.host == addr.host)
                .count()
                > 1;
            match (shared, addr.port) {
                (false, _) => addr.host.clone(),
                (true, Some(port)) => format!("{}:{port}", addr.host),
                (true, None) => {
                    let key = announced.key.as_str();
                    format!("{} {}", addr.host, key.get(7..15).unwrap_or(key))
                }
            }
        })
        .collect();
    peers.extend(
        cis.into_iter()
            .zip(labels)
            .map(|((announced, _), label)| Announced { label, ..announced }),
    );
    peers
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    const FP_A: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
    const FP_B: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000002";

    fn host(fingerprint: &str, alias: &str, user: Option<&str>) -> KnownHost {
        KnownHost {
            fingerprint: fingerprint.to_owned(),
            alias: alias.to_owned(),
            user: user.map(str::to_owned),
            ask: true,
        }
    }

    /// A host link is one user of one host: its section key names both, so
    /// a second user of the host would be a second section, and its label
    /// is the host's alias alone while it is the only one.
    #[test]
    fn a_host_link_is_keyed_by_host_and_user_and_labelled_by_alias() {
        let routing = Routing::new(None, Vec::new());
        let peers = announced_peers(&[host(FP_A, "tuco-pc", Some("hannes"))], &[], &routing);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].key.as_str(), format!("{FP_A}/hannes"));
        assert_eq!(peers[0].label, "tuco-pc");
        assert!(matches!(&peers[0].peer, Peer::Host(route) if route.host.user == "hannes"));
    }

    /// Two users of one host are two sections, told apart by the user; a
    /// host whose user is not known yet has none.
    #[test]
    fn two_users_of_one_host_are_labelled_by_user() {
        let routing = Routing::new(None, Vec::new());
        let peers = announced_peers(
            &[
                host(FP_A, "home-a", Some("hannes")),
                host(FP_A, "home-a", Some("zeughaus")),
                host(FP_B, "work-a", None),
            ],
            &[],
            &routing,
        );
        let labels: Vec<&str> = peers.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["home-a/hannes", "home-a/zeughaus"]);
    }

    /// A CI is keyed by the fingerprint its URL pins, which no host link's
    /// key can be, and labelled by its host.
    #[test]
    fn a_ci_is_keyed_by_its_fingerprint() {
        let routing = Routing::new(None, Vec::new());
        let ci = format!("weida://{FP_B}@10.8.0.1:7444/");
        let peers = announced_peers(
            &[host(FP_B, "sadala", Some("hannes"))],
            std::slice::from_ref(&ci),
            &routing,
        );
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[1].key.as_str(), FP_B);
        assert_eq!(peers[1].peer, Peer::Ci(Endpoint(ci)));
        assert_eq!(peers[1].label, "10.8.0.1");
        assert_ne!(peers[0].key, peers[1].key);
    }
}

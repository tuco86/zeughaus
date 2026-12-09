//! The CI page's data and views: what this editor shows of a CI.
//!
//! The editor holds only what it was told over `/ci` and computes no
//! status; when the CI announces that a pipeline changed it asks for that
//! pipeline again. Views and repositories get ids this module mints and no
//! CI knows.
//!
//! A channel lists the channel's pipelines, newest on top, in a plain
//! scrollable: per pipeline its trigger, commit and status over a drawing of
//! its jobs. The jobs are cards laid out by what they need, joined by cables
//! drawn with the node graph's renderer; nothing in it pans, zooms or moves.
//! Pressing a job asks the CI for a transcript: a kraxn session of the CI
//! that copies the job's output, live while the job runs, which a tab of
//! its own in the project's group shows read-only, right after the
//! channel's tab.
//!
//! Native only: the browser editor reaches no runner.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};

use iced::widget::text::Wrapping;
use iced::widget::{
    Space, button, column, container, pin, responsive, row, rule, scrollable, stack, text, tooltip,
};
use iced::{Alignment, Color, Element, Length, Padding, Point, Size, Task};
use iced_nodegraph_sdf::Shape;
use iced_tabs::scroll;
use zeughaus_core::NodeId;
use zeughaus_link::{
    CiOverview, CiReply, CiRequest, JobView, MachineJob, MachineView, PipelineView, QueuedView,
};
use zeughaus_theme::Theme;
use zeughaus_workspace::TerminalId;

use self::cables::{Cables, cable};
use super::layout::auto_cells;
use super::terminal::TermRef;
use super::{App, unavailable};
use crate::feed;
use crate::message::{CiMsg, CiShortcut, Message};
use crate::term;
use crate::transport::Endpoint;
use crate::workspace::RunnerKey;

mod ask;
mod cables;
mod onboard;
pub(super) mod page;
mod plans;
mod review;
mod ticket;

pub(super) use self::review::ReviewDraft;
pub(super) use self::ticket::TicketPopout;

/// Pipelines asked for at a time: a channel's first page, and each page
/// "Load older" adds.
const PAGE: u32 = 20;
/// How old the last overview may be before a view says the CI is silent:
/// three rounds of the five-second clock.
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(15);
/// The widest a channel's list grows.
const LIST_MAX_WIDTH: f32 = 1200.0;
/// The advance of one letter of the editor's monospaced face, in ems.
const GLYPH_ADVANCE: f32 = 0.55;

/// The scrollable of a channel's list, which the cursor keys move.
fn list_id(view: u64) -> iced::widget::Id {
    iced::widget::Id::from(format!("ci-list-{view}"))
}

/// The size of a job's card. It is a fixed box, so a pipeline's drawing can
/// be sized without measuring what is in it.
const JOB_WIDTH: f32 = 212.0;
const JOB_HEIGHT: f32 = 52.0;
/// Space between two columns of cards: the room a cable bends in.
const COLUMN_GAP: f32 = 56.0;
/// Space between two cards of one column.
const ROW_GAP: f32 = 12.0;
/// Characters of a job's note its card shows.
const NOTE_CHARS: usize = 60;
/// Characters of a card's second line: what fits beside the glyph.
const CARD_CHARS: usize = 26;
/// Lines of a failed job's log its pipeline shows.
const EXCERPT_LINES: usize = 14;
/// Lines before the cause line shown with it: the test or step it is in.
const EXCERPT_CONTEXT: usize = 2;

/// The spacing scale of the CI views.
const SP_1: f32 = 4.0;
const SP_2: f32 = 8.0;
const SP_3: f32 = 12.0;
const SP_4: f32 = 16.0;
/// Text sizes: secondary lines, and everything else.
const TEXT_SM: f32 = 12.0;
const TEXT_MD: f32 = 14.0;
/// Status glyphs, and the dot of a machine's state.
const ICON_SIZE: f32 = 16.0;
const DOT_SIZE: f32 = 10.0;
/// The column a row's status glyph stands in, so text after it aligns.
const ICON_COLUMN: f32 = 20.0;
/// The column of a pipeline row's duration and age.
const TIME_COLUMN: f32 = 72.0;
/// The height of a view's toolbar, the same with and without buttons.
const TOOLBAR_HEIGHT: f32 = 40.0;
/// Buttons reach the 24 px pointer target floor.
const BUTTON_HEIGHT: f32 = 26.0;
const RADIUS: f32 = 6.0;
/// Column widths of the Runners table.
const MACHINE_WIDTH: f32 = 160.0;
const STATE_WIDTH: f32 = 150.0;

/// A host a CI lists: the editor reaches it through its route, and through
/// the CIs it is parked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectoryHost {
    /// As `weida::Fingerprint` writes it, the spelling a host link's key
    /// holds.
    pub fingerprint: String,
    pub alias: String,
    /// The `ip:port` pairs it announced, dialled directly.
    pub addresses: Vec<String>,
    /// The CIs it is parked at, by URL: none while it is offline at all.
    pub ci: Vec<String>,
}

impl DirectoryHost {
    /// What the routes are told of it.
    fn entry(&self) -> zeughaus_route::client::HostEntry {
        zeughaus_route::client::HostEntry {
            fingerprint: self.fingerprint.clone(),
            alias: self.alias.clone(),
            addresses: self.addresses.clone(),
            ci: self.ci.clone(),
        }
    }
}

impl App {
    /// Every host the connected CIs list, with a fingerprint that is one; the
    /// first CI wins an alias and addresses both list.
    pub(super) fn directory_hosts(&self) -> Vec<DirectoryHost> {
        let mut out: Vec<DirectoryHost> = Vec::new();
        for client in self.ci.values() {
            let Some(overview) = &client.overview else {
                continue;
            };
            for host in &overview.hosts {
                let Some(fingerprint) = crate::transport::fingerprint(&host.fingerprint) else {
                    continue;
                };
                let at = match out
                    .iter()
                    .position(|known| known.fingerprint == fingerprint)
                {
                    Some(at) => at,
                    None => {
                        out.push(DirectoryHost {
                            fingerprint,
                            alias: host.alias.clone(),
                            addresses: host.addresses.clone(),
                            ci: Vec::new(),
                        });
                        out.len() - 1
                    }
                };
                if host.online {
                    out[at].ci.push(client.endpoint.0.clone());
                }
            }
        }
        out
    }

    /// Hands the routes what the CIs say of the hosts when it changed, and
    /// links the hosts that are new.
    pub(super) fn refresh_directory(&mut self) -> Task<Message> {
        let hosts = self.directory_hosts();
        if hosts == self.directory {
            return Task::none();
        }
        self.routing
            .set_hosts(hosts.iter().map(DirectoryHost::entry).collect());
        self.directory = hosts;
        self.reconcile_runtime()
    }
}

/// This editor's view of one runner's CI.
pub(super) struct CiClient {
    /// Where the runner serves. A different one is a different runner process,
    /// whose terminals and pipelines these views do not describe.
    endpoint: Endpoint,
    /// The runner's label, which the section's is made of.
    label: String,
    overview: Option<CiOverview>,
    /// Whether an overview is on its way. One at a time: the clock and every
    /// change event ask, and answering all of them would be a storm.
    overview_pending: bool,
    /// A change arrived while one was on its way, which may not have seen it.
    overview_again: bool,
    /// Why the last overview did not arrive, while none has.
    error: Option<String>,
    /// The next id for a view or a group. Ids are never reused in a session,
    /// so a message for a view that is gone cannot reach another one.
    next_id: u64,
    repos: BTreeMap<String, Repo>,
    views: BTreeMap<u64, ChannelState>,
    /// The transcripts of the jobs with a tab, by channel view, pipeline
    /// and job.
    transcripts: BTreeMap<JobRef, Transcript>,
    /// The Plans tab of each repository, by its view id.
    plans: BTreeMap<u64, plans::PlansState>,
    /// Pipelines being fetched after a change event, and whether another
    /// change arrived meanwhile: a reply older than the last event would
    /// otherwise be the last word.
    fetching: HashMap<(String, u64), bool>,
    /// When the last overview arrived: a CI that went away leaves its
    /// request waiting, not failing, so the age is what tells.
    last_overview: Option<std::time::Instant>,
    /// What the user has picked and typed for each open ask, by its id.
    ask_drafts: BTreeMap<u64, ask::AskDraft>,
}

/// A repository: its Plans view and the views of its channels.
struct Repo {
    /// The view id of its Plans.
    plans: u64,
    /// Channel name to view id.
    channels: BTreeMap<String, u64>,
}

/// One channel's view: the pipelines loaded so far.
struct ChannelState {
    repo: String,
    channel: String,
    /// Newest first.
    pipelines: Vec<Shown>,
    /// Whether the first page has arrived. A change that comes before it is
    /// part of it.
    loaded: bool,
    /// Whether the newest page is out of date because asking for it failed:
    /// the next overview asks again.
    stale: bool,
    loading: bool,
    /// Whether the runner has nothing older than the last pipeline loaded.
    exhausted: bool,
    error: Option<String>,
    /// Pipelines the user opened or closed against their default: the
    /// newest one and the running ones are open, the rest closed.
    toggled: HashSet<u64>,
    /// Pipelines with a rerun or cancel on its way, whose buttons wait.
    acting: HashSet<u64>,
    /// What the last rerun or cancel came to.
    notice: Option<Notice>,
    /// The pipeline the arrow keys are on, which Enter opens or closes.
    cursor: Option<u64>,
}

/// The answer to a rerun or a cancel, said in the toolbar until the next.
struct Notice {
    text: String,
    failed: bool,
}

/// A job of a channel view's pipeline: what a transcript and its tab are
/// known by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct JobRef {
    pub(crate) view: u64,
    pub(crate) number: u64,
    pub(crate) job: String,
}

/// A job's transcript: a kraxn session of the CI's, which a view joins.
#[derive(Default)]
struct Transcript {
    /// The session's name, once the CI has answered.
    session: Option<String>,
    /// While the job runs, where its terminal is.
    live: Option<zeughaus_link::ci::LiveRoute>,
    /// Why there is no session, or why it cannot be viewed.
    error: Option<String>,
}

/// A pipeline as the runner reported it, with what is drawn from it worked
/// out once rather than on every frame.
struct Shown {
    pipeline: PipelineView,
    jobs: JobGraph,
}

impl Shown {
    fn new(pipeline: PipelineView) -> Shown {
        Shown {
            jobs: JobGraph::of(&pipeline),
            pipeline,
        }
    }
}

/// The drawing of a pipeline's jobs: where each card goes and the cables
/// between them, in the drawing's own coordinates.
struct JobGraph {
    size: Size,
    /// Top left corner of each job's card, in the pipeline's order.
    cards: Vec<Point>,
    /// One per need, from the right edge of the needed job's card to the
    /// left edge of the needing one's.
    cables: Vec<Shape>,
    /// One per entry of `cables`: the set of the needed job is moving to
    /// the runner of the needing one right now.
    flowing: Vec<bool>,
    /// Where a cable meets a card, once per card edge.
    ports: Vec<[f32; 2]>,
}

/// `text` on one line, cut after `limit` characters.
fn flatten(text: &str, limit: usize) -> String {
    text.chars()
        .take(limit)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

impl JobGraph {
    fn of(pipeline: &PipelineView) -> JobGraph {
        let jobs = &pipeline.jobs;
        let index: HashMap<&str, usize> = jobs
            .iter()
            .enumerate()
            .map(|(at, job)| (job.name.as_str(), at))
            .collect();
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for (to, job) in jobs.iter().enumerate() {
            for need in &job.needs {
                if let Some(&from) = index.get(need.as_str())
                    && from != to
                    && !edges.contains(&(from, to))
                {
                    edges.push((from, to));
                }
            }
        }

        let nodes: Vec<NodeId> = (0..jobs.len() as u64).map(NodeId).collect();
        let wires: Vec<(NodeId, NodeId)> = edges
            .iter()
            .map(|&(from, to)| (NodeId(from as u64), NodeId(to as u64)))
            .collect();
        let mut cards = vec![Point::ORIGIN; jobs.len()];
        for (node, (column, row)) in auto_cells(&nodes, &wires) {
            if let Some(card) = cards.get_mut(node.0 as usize) {
                *card = Point::new(
                    column as f32 * (JOB_WIDTH + COLUMN_GAP),
                    row as f32 * (JOB_HEIGHT + ROW_GAP),
                );
            }
        }

        let output = |at: usize| [cards[at].x + JOB_WIDTH, cards[at].y + JOB_HEIGHT * 0.5];
        let input = |at: usize| [cards[at].x, cards[at].y + JOB_HEIGHT * 0.5];
        let cables = edges
            .iter()
            .map(|&(from, to)| cable(output(from), input(to)))
            .collect();
        let flowing = edges
            .iter()
            .map(|&(from, to)| {
                jobs[to]
                    .transfers
                    .iter()
                    .any(|t| t.finished.is_none() && t.need == jobs[from].name)
            })
            .collect();
        let mut outputs = vec![false; jobs.len()];
        let mut inputs = vec![false; jobs.len()];
        for &(from, to) in &edges {
            outputs[from] = true;
            inputs[to] = true;
        }
        let ports = (0..jobs.len())
            .filter(|&at| outputs[at])
            .map(output)
            .chain((0..jobs.len()).filter(|&at| inputs[at]).map(input))
            .collect();

        let size = if cards.is_empty() {
            Size::ZERO
        } else {
            let right = cards.iter().map(|card| card.x).fold(0.0, f32::max);
            let bottom = cards.iter().map(|card| card.y).fold(0.0, f32::max);
            Size::new(right + JOB_WIDTH, bottom + JOB_HEIGHT)
        };
        JobGraph {
            size,
            cards,
            cables,
            flowing,
            ports,
        }
    }
}

impl ChannelState {
    fn new(repo: &str, channel: &str) -> ChannelState {
        ChannelState {
            repo: repo.to_owned(),
            channel: channel.to_owned(),
            pipelines: Vec::new(),
            loaded: false,
            loading: false,
            stale: false,
            exhausted: false,
            error: None,
            toggled: HashSet::new(),
            acting: HashSet::new(),
            notice: None,
            cursor: None,
        }
    }

    /// Moves the cursor `step` pipelines down the list (up when negative),
    /// stopping at either end; a list without a cursor starts at its top.
    fn step(&mut self, step: isize) {
        let numbers: Vec<u64> = self.pipelines.iter().map(|s| s.pipeline.number).collect();
        if numbers.is_empty() {
            return;
        }
        let at = match self
            .cursor
            .and_then(|c| numbers.iter().position(|&n| n == c))
        {
            Some(at) => (at as isize + step).clamp(0, numbers.len() as isize - 1) as usize,
            None => 0,
        };
        self.cursor = Some(numbers[at]);
    }

    /// Whether the pipeline at `at` in the list shows its jobs: the newest
    /// and every one still going do, unless the user closed them, and the
    /// user opens any other.
    fn is_open(&self, at: usize, pipeline: &PipelineView) -> bool {
        let open = at == 0 || (pipeline.finished.is_none() && pipeline.status == "running");
        open != self.toggled.contains(&pipeline.number)
    }

    /// Opens a closed pipeline and closes an open one.
    fn toggle(&mut self, number: u64) {
        if !self.toggled.remove(&number) {
            self.toggled.insert(number);
        }
    }

    /// What a rerun or a cancel came to, for the toolbar.
    fn acted(&mut self, number: u64, cancel: bool, result: Result<(), String>) {
        self.acting.remove(&number);
        self.notice = Some(match (result, cancel) {
            (Ok(()), true) => Notice {
                text: format!("Cancelling #{number}"),
                failed: false,
            },
            (Ok(()), false) => Notice {
                text: format!("Queued a rerun of #{number}"),
                failed: false,
            },
            (Err(e), cancel) => Notice {
                text: format!(
                    "{} #{number} refused: {e}",
                    if cancel { "Cancelling" } else { "Rerunning" }
                ),
                failed: true,
            },
        });
    }

    /// What a pipeline's change says about this channel: the pipeline is in
    /// it, now as `found`, or it is not (it moved to another channel, or the
    /// runner dropped it).
    fn changed(&mut self, number: u64, found: Option<&PipelineView>) {
        // Before the first page there is nothing to keep current, and the page
        // will have the change.
        if !self.loaded {
            return;
        }
        match found {
            Some(pipeline) if pipeline.channel == self.channel => {
                self.upsert(pipeline.clone());
            }
            _ => self
                .pipelines
                .retain(|shown| shown.pipeline.number != number),
        }
    }

    /// Whether a pipeline or a job of the channel is running with a start
    /// to count from: what a ticking clock has to redraw.
    fn ticking(&self) -> bool {
        self.pipelines.iter().any(|shown| {
            let pipeline = &shown.pipeline;
            (pipeline.finished.is_none() && matches!(Tone::of(&pipeline.status), Tone::Active))
                || pipeline.jobs.iter().any(|job| {
                    job.started.is_some()
                        && job.finished.is_none()
                        && matches!(Tone::of(&job.status), Tone::Active)
                })
        })
    }

    fn upsert(&mut self, pipeline: PipelineView) {
        let number = pipeline.number;
        // Newest first, so a number sorts after the ones above it.
        match self
            .pipelines
            .binary_search_by(|shown| number.cmp(&shown.pipeline.number))
        {
            Ok(at) => self.pipelines[at] = Shown::new(pipeline),
            // Older than everything shown while older ones may exist: the page
            // "Load older" fetches has it, and a gap would not.
            Err(at)
                if at == self.pipelines.len() && !self.pipelines.is_empty() && !self.exhausted => {}
            Err(at) => self.pipelines.insert(at, Shown::new(pipeline)),
        }
    }
}

impl CiClient {
    fn new(endpoint: Endpoint, label: String) -> CiClient {
        CiClient {
            endpoint,
            label,
            overview: None,
            overview_pending: false,
            overview_again: false,
            error: None,
            next_id: 1,
            repos: BTreeMap::new(),
            views: BTreeMap::new(),
            transcripts: BTreeMap::new(),
            plans: BTreeMap::new(),
            fetching: HashMap::new(),
            last_overview: None,
            ask_drafts: BTreeMap::new(),
        }
    }

    fn mint(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Whether a job's transcript can be viewed, once the CI has answered,
    /// or why not; `None` without a tab.
    pub(super) fn transcript_of(&self, job: &JobRef) -> Option<Result<bool, &str>> {
        let transcript = self.transcripts.get(job)?;
        Some(match &transcript.error {
            Some(error) => Err(error),
            None => Ok(transcript.session.is_some()),
        })
    }

    /// A repository, with an id minted for its Plans view the first time it
    /// is seen.
    fn repo_of(&mut self, repo: &str) -> &mut Repo {
        if !self.repos.contains_key(repo) {
            let plans = self.mint();
            self.plans.insert(plans, plans::PlansState::new(repo));
            self.repos.insert(
                repo.to_owned(),
                Repo {
                    plans,
                    channels: BTreeMap::new(),
                },
            );
        }
        self.repos.get_mut(repo).expect("inserted above")
    }

    /// The view of a channel, with ids minted for it and its repository the
    /// first time either is seen.
    fn view_of(&mut self, repo: &str, channel: &str) -> u64 {
        if let Some(&view) = self.repo_of(repo).channels.get(channel) {
            return view;
        }
        let view = self.mint();
        self.views.insert(view, ChannelState::new(repo, channel));
        if let Some(known) = self.repos.get_mut(repo) {
            known.channels.insert(channel.to_owned(), view);
        }
        view
    }

    /// The CI's agent sessions, live ones and the newest ended ones.
    pub(super) fn sessions(&self) -> impl Iterator<Item = &zeughaus_link::SessionView> {
        self.overview.iter().flat_map(|overview| &overview.sessions)
    }

    /// The CI's live claims.
    pub(super) fn claims(&self) -> impl Iterator<Item = &zeughaus_link::ClaimView> {
        self.overview.iter().flat_map(|overview| &overview.claims)
    }

    /// The live claim on `subject`.
    pub(super) fn claim_on(
        &self,
        subject: &zeughaus_link::ClaimSubject,
    ) -> Option<&zeughaus_link::ClaimView> {
        self.claims().find(|claim| claim.subject == *subject)
    }

    /// The runner and terminal that hold `claim`, when this editor knows
    /// the runner.
    pub(super) fn holder_target(
        &self,
        claim: &zeughaus_link::ClaimView,
    ) -> Option<(RunnerKey, TerminalId)> {
        Some((
            self.runner_key(&claim.holder.runner)?,
            TerminalId(claim.holder.terminal),
        ))
    }

    /// Every repository of the CI's `ci.toml` (and pending onboarding).
    pub(super) fn repo_docs(&self) -> impl Iterator<Item = &zeughaus_link::RepoDocsView> {
        self.overview.iter().flat_map(|overview| &overview.repos)
    }

    /// The repository of the CI whose origin is `origin`.
    pub(super) fn repo_docs_by_origin(&self, origin: &str) -> Option<&zeughaus_link::RepoDocsView> {
        self.repo_docs().find(|repo| repo.origin == origin)
    }

    /// The repository named `repo`.
    pub(super) fn repo_docs_named(&self, repo: &str) -> Option<&zeughaus_link::RepoDocsView> {
        self.repo_docs().find(|known| known.repo == repo)
    }

    /// The view id of `repo`'s `channel`, while the CI lists it.
    pub(super) fn channel_view(&self, repo: &str, channel: &str) -> Option<u64> {
        self.repos.get(repo)?.channels.get(channel).copied()
    }

    /// The Plans view id of `repo`.
    pub(super) fn plans_view_of(&self, repo: &str) -> Option<u64> {
        self.repos.get(repo).map(|known| known.plans)
    }

    /// The origin of the repository channel view `view` belongs to.
    pub(super) fn origin_of_view(&self, view: u64) -> Option<String> {
        let repo = &self.views.get(&view)?.repo;
        Some(self.repo_docs_named(repo)?.origin.clone())
    }

    /// The channel that channel view `view` shows.
    pub(super) fn channel_name(&self, view: u64) -> Option<&str> {
        Some(self.views.get(&view)?.channel.as_str())
    }

    /// The repository and channel that channel view `view` shows.
    pub(super) fn view_channel(&self, view: u64) -> Option<(&str, &str)> {
        let state = self.views.get(&view)?;
        Some((state.repo.as_str(), state.channel.as_str()))
    }

    /// `repo`'s channels as the CI's overview lists them: dev, nightly and
    /// release first, then the rest by name.
    pub(super) fn channels_of(&self, repo: &str) -> Vec<&zeughaus_link::ChannelView> {
        let rank = |name: &str| match name {
            "dev" => 0,
            "nightly" => 1,
            "release" => 2,
            _ => 3,
        };
        let mut channels: Vec<&zeughaus_link::ChannelView> = self
            .overview
            .iter()
            .flat_map(|overview| &overview.channels)
            .filter(|channel| channel.repo == repo)
            .collect();
        channels
            .sort_by(|a, b| (rank(&a.channel), &a.channel).cmp(&(rank(&b.channel), &b.channel)));
        channels
    }

    fn ask_overview(&mut self, key: &RunnerKey) -> Task<Message> {
        if self.overview_pending {
            return Task::none();
        }
        self.overview_pending = true;
        let key = key.clone();
        Task::perform(overview(self.endpoint.clone()), move |result| {
            Message::Ci(key, CiMsg::Overview(result.map(Box::new)))
        })
    }

    fn overview_arrived(
        &mut self,
        key: &RunnerKey,
        result: Result<CiOverview, String>,
    ) -> Task<Message> {
        self.overview_pending = false;
        let mut tasks = Vec::new();
        match result {
            Ok(overview) => {
                self.error = None;
                self.last_overview = Some(std::time::Instant::now());
                // Sorted, so that the same repositories and channels get the
                // same ids in every session: a restart brings the tab in
                // front back. A repository is known by its channels or by
                // being in `ci.toml`, which the overview's `repos` lists.
                let mut repos: Vec<&str> = overview
                    .channels
                    .iter()
                    .map(|c| c.repo.as_str())
                    .chain(overview.repos.iter().map(|r| r.repo.as_str()))
                    .collect();
                repos.sort_unstable();
                repos.dedup();
                for &repo in &repos {
                    self.repo_of(repo);
                }
                let mut channels: Vec<(&str, &str)> = overview
                    .channels
                    .iter()
                    .map(|c| (c.repo.as_str(), c.channel.as_str()))
                    .collect();
                channels.sort_unstable();
                for &(repo, channel) in &channels {
                    self.view_of(repo, channel);
                }
                tasks.extend(self.forget_unlisted(&repos, &channels));
                self.ask_drafts
                    .retain(|id, _| overview.asks.iter().any(|ask| ask.id == *id));
                self.overview = Some(overview);
                // The first page of a channel no view has loaded yet, and of
                // one whose last attempt failed.
                let behind: Vec<u64> = self
                    .views
                    .iter()
                    .filter(|(_, state)| (!state.loaded || state.stale) && !state.loading)
                    .map(|(view, _)| *view)
                    .collect();
                for view in behind {
                    tasks.push(self.ask_pipelines(key, view, false));
                }
                // The documents of every repository whose Plans tab has not
                // loaded them, or whose last attempt failed.
                let behind: Vec<u64> = self
                    .plans
                    .iter()
                    .filter(|(_, state)| state.behind())
                    .map(|(view, _)| *view)
                    .collect();
                for view in behind {
                    tasks.push(self.ask_docs(key, view));
                }
            }
            Err(e) => self.error = Some(e),
        }
        if std::mem::take(&mut self.overview_again) {
            tasks.push(self.ask_overview(key));
        }
        Task::batch(tasks)
    }

    /// Drops the views of channels the runner no longer lists (a repository
    /// taken out of `ci.toml`, a channel whose last pipeline was pruned) and
    /// the repositories neither listed nor left with a channel, closing the
    /// transcripts they held. `repos` and `listed` are sorted.
    fn forget_unlisted(&mut self, repos: &[&str], listed: &[(&str, &str)]) -> Vec<Task<Message>> {
        let mut tasks = Vec::new();
        for (repo, known) in &mut self.repos {
            known.channels.retain(|channel, view| {
                if listed
                    .binary_search(&(repo.as_str(), channel.as_str()))
                    .is_ok()
                {
                    return true;
                }
                self.views.remove(view);
                let view = *view;
                let gone: Vec<JobRef> = self
                    .transcripts
                    .keys()
                    .filter(|job| job.view == view)
                    .cloned()
                    .collect();
                for job in gone {
                    if let Some(transcript) = self.transcripts.remove(&job) {
                        tasks.extend(closing(&self.endpoint, transcript));
                    }
                }
                false
            });
        }
        let plans = &mut self.plans;
        self.repos.retain(|repo, known| {
            let keep = !known.channels.is_empty() || repos.binary_search(&repo.as_str()).is_ok();
            if !keep {
                plans.remove(&known.plans);
            }
            keep
        });
        self.fetching
            .retain(|(repo, _), _| self.repos.contains_key(repo));
        tasks
    }

    /// A channel's first page, or with `older` the page after the last
    /// pipeline shown.
    fn ask_pipelines(&mut self, key: &RunnerKey, view: u64, older: bool) -> Task<Message> {
        let Some(state) = self.views.get_mut(&view) else {
            return Task::none();
        };
        if state.loading {
            return Task::none();
        }
        let before = if older {
            match state.pipelines.last() {
                Some(last) => Some(last.pipeline.number),
                None => return Task::none(),
            }
        } else {
            None
        };
        state.loading = true;
        let (repo, channel) = (state.repo.clone(), state.channel.clone());
        let key = key.clone();
        Task::perform(
            pipelines(self.endpoint.clone(), repo, channel, before),
            move |result| {
                Message::Ci(
                    key,
                    CiMsg::Pipelines {
                        view,
                        older,
                        result,
                    },
                )
            },
        )
    }

    fn pipelines_arrived(
        &mut self,
        view: u64,
        older: bool,
        result: Result<Vec<PipelineView>, String>,
    ) {
        let Some(state) = self.views.get_mut(&view) else {
            return;
        };
        state.loading = false;
        let page = match result {
            Ok(page) => page,
            Err(e) => {
                state.error = Some(e);
                state.stale |= !older;
                return;
            }
        };
        state.error = None;
        state.stale &= older;
        state.loaded = true;
        state.exhausted = page.len() < PAGE as usize;
        // Kept newest first: a runner that sent them otherwise must not break
        // that, nor show one pipeline twice.
        let mut page = page;
        page.sort_by_key(|pipeline| std::cmp::Reverse(pipeline.number));
        page.dedup_by_key(|pipeline| pipeline.number);
        let page = page.into_iter().map(Shown::new);
        if older {
            let last = state
                .pipelines
                .last()
                .map_or(u64::MAX, |shown| shown.pipeline.number);
            state
                .pipelines
                .extend(page.filter(|shown| shown.pipeline.number < last));
        } else {
            state.pipelines = page.collect();
        }
    }

    /// One pipeline again, after the runner said it changed. A second change
    /// while the answer is on its way is asked for once that answer is in.
    fn ask_pipeline(&mut self, key: &RunnerKey, repo: String, number: u64) -> Task<Message> {
        match self.fetching.entry((repo.clone(), number)) {
            Entry::Occupied(mut asked) => {
                *asked.get_mut() = true;
                Task::none()
            }
            Entry::Vacant(slot) => {
                slot.insert(false);
                let key = key.clone();
                Task::perform(
                    pipeline(self.endpoint.clone(), repo.clone(), number),
                    move |result| {
                        Message::Ci(
                            key,
                            CiMsg::Pipeline {
                                repo,
                                number,
                                result,
                            },
                        )
                    },
                )
            }
        }
    }

    fn pipeline_arrived(
        &mut self,
        key: &RunnerKey,
        repo: String,
        number: u64,
        result: Result<Option<Box<PipelineView>>, String>,
    ) -> Task<Message> {
        let again = self
            .fetching
            .remove(&(repo.clone(), number))
            .unwrap_or(false);
        if let Ok(found) = result
            && let Some(known) = self.repos.get(&repo)
        {
            // Every channel of the repository: a pipeline that moved to
            // another channel leaves this one.
            for view in known.channels.values() {
                if let Some(state) = self.views.get_mut(view) {
                    state.changed(number, found.as_deref());
                }
            }
        }
        if again {
            self.ask_pipeline(key, repo, number)
        } else {
            Task::none()
        }
    }

    /// Asks for the transcript of a job that has none yet, or whose last
    /// request failed; one on its way or open is left as it is.
    fn open_job(&mut self, key: &RunnerKey, job: JobRef) -> Task<Message> {
        let Some(state) = self.views.get(&job.view) else {
            return Task::none();
        };
        let repo = state.repo.clone();
        match self.transcripts.get_mut(&job) {
            Some(transcript) if transcript.error.is_none() => return Task::none(),
            Some(transcript) => transcript.error = None,
            None => {
                self.transcripts.insert(job.clone(), Transcript::default());
            }
        }
        self.ask_transcript(key, repo, job)
    }

    fn ask_transcript(&self, key: &RunnerKey, repo: String, job: JobRef) -> Task<Message> {
        let key = key.clone();
        Task::perform(
            transcript(self.endpoint.clone(), repo, job.number, job.job.clone()),
            move |result| {
                Message::Ci(
                    key,
                    CiMsg::Transcript {
                        view: job.view,
                        number: job.number,
                        job: job.job,
                        result,
                    },
                )
            },
        )
    }

    /// What the CI answered a request for a transcript. A job whose tab was
    /// closed meanwhile gets a stored transcript withdrawn again.
    fn transcript_arrived(
        &mut self,
        job: &JobRef,
        result: Result<(String, Option<zeughaus_link::ci::LiveRoute>), String>,
    ) -> Task<Message> {
        match (self.transcripts.get_mut(job), result) {
            (Some(transcript), Ok((session, live))) => {
                transcript.session = Some(session);
                transcript.live = live;
                transcript.error = None;
                Task::none()
            }
            (Some(transcript), Err(e)) => {
                transcript.error = Some(e);
                Task::none()
            }
            (None, Ok((session, live))) => {
                let transcript = Transcript {
                    session: Some(session),
                    live,
                    error: None,
                };
                closing(&self.endpoint, transcript).unwrap_or_else(Task::none)
            }
            (None, Err(_)) => Task::none(),
        }
    }

    /// Takes a job's transcript away, withdrawing a stored one on the CI.
    fn close_job(&mut self, job: &JobRef) -> Task<Message> {
        self.transcripts
            .remove(job)
            .and_then(|transcript| closing(&self.endpoint, transcript))
            .unwrap_or_else(Task::none)
    }

    /// Asks the CI to run a pipeline's commit again, or with `cancel` to stop
    /// it. The pipeline's buttons wait for the answer.
    fn act(&mut self, key: &RunnerKey, view: u64, number: u64, cancel: bool) -> Task<Message> {
        let Some(state) = self.views.get_mut(&view) else {
            return Task::none();
        };
        if !state.acting.insert(number) {
            return Task::none();
        }
        state.notice = None;
        let (key, repo) = (key.clone(), state.repo.clone());
        Task::perform(
            act(self.endpoint.clone(), repo, number, cancel),
            move |result| {
                Message::Ci(
                    key,
                    CiMsg::Acted {
                        view,
                        number,
                        cancel,
                        result,
                    },
                )
            },
        )
    }
}

/// The task that withdraws a stored transcript on the CI, which the view
/// has let go of. One of a running job is the CI's own live copy, which it
/// keeps for the archive and withdraws itself.
fn closing(endpoint: &Endpoint, transcript: Transcript) -> Option<Task<Message>> {
    match transcript {
        Transcript {
            session: Some(session),
            live: None,
            ..
        } => Some(close(endpoint.clone(), session)),
        _ => None,
    }
}

/// Withdraws a stored transcript and does not wait for the answer: the view
/// has already let go of it, and the CI withdraws the least recently asked
/// one by itself when there are too many.
fn close(endpoint: Endpoint, session: String) -> Task<Message> {
    Task::future(async move {
        if let Err(e) = close_transcript(endpoint, session.clone()).await {
            eprintln!("[ci] transcript {session} not closed: {e}");
        }
    })
    .discard()
}

const UNEXPECTED: &str = "ci: the runner answered another question";

async fn overview(endpoint: Endpoint) -> Result<CiOverview, String> {
    match feed::ci(endpoint, CiRequest::Overview).await? {
        CiReply::Overview { overview } => Ok(overview),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

async fn pipelines(
    endpoint: Endpoint,
    repo: String,
    channel: String,
    before: Option<u64>,
) -> Result<Vec<PipelineView>, String> {
    let request = CiRequest::Pipelines {
        repo,
        channel,
        before,
        limit: PAGE,
    };
    match feed::ci(endpoint, request).await? {
        CiReply::Pipelines { pipelines } => Ok(pipelines),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

async fn pipeline(
    endpoint: Endpoint,
    repo: String,
    number: u64,
) -> Result<Option<Box<PipelineView>>, String> {
    match feed::ci(endpoint, CiRequest::Pipeline { repo, number }).await? {
        CiReply::Pipeline { pipeline } => Ok(pipeline),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

async fn transcript(
    endpoint: Endpoint,
    repo: String,
    number: u64,
    job: String,
) -> Result<(String, Option<zeughaus_link::ci::LiveRoute>), String> {
    match feed::ci(endpoint, CiRequest::OpenTranscript { repo, number, job }).await? {
        CiReply::Transcript { session, live } => Ok((session, live)),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

async fn close_transcript(endpoint: Endpoint, session: String) -> Result<(), String> {
    match feed::ci(endpoint, CiRequest::CloseTranscript { session }).await? {
        CiReply::Closed => Ok(()),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

async fn act(endpoint: Endpoint, repo: String, number: u64, cancel: bool) -> Result<(), String> {
    let request = if cancel {
        CiRequest::Cancel { repo, number }
    } else {
        CiRequest::Rerun { repo, number }
    };
    match feed::ci(endpoint, request).await? {
        CiReply::Accepted => Ok(()),
        _ => Err(UNEXPECTED.to_owned()),
    }
}

impl App {
    /// Brings the CI clients in line with the CI links: one per connected
    /// CI service.
    ///
    /// A client stays while its CI restarts -- its traffic is lost for a
    /// moment, and a CI without a pinned port comes back on another one -- so
    /// the page does not change under the user; it goes when the link is
    /// gone. The overview of a new client is asked for here, which is why
    /// this returns a task.
    pub(super) fn sync_ci_sections(&mut self) -> Task<Message> {
        let ended: Vec<RunnerKey> = self
            .ci
            .keys()
            .filter(|key| {
                self.runtime
                    .links
                    .get(*key)
                    .and_then(|link| link.endpoint())
                    .is_none()
            })
            .cloned()
            .collect();
        for key in ended {
            self.ci.remove(&key);
            self.terms
                .retain(|term, _| !matches!(term, TermRef::Job(ci, _) if *ci == key));
        }

        let mut tasks = Vec::new();
        for (key, link) in &self.runtime.links {
            if let Some(endpoint) = link.endpoint()
                && !self.ci.contains_key(key)
            {
                let mut client = CiClient::new(endpoint.clone(), link.label.clone());
                tasks.push(client.ask_overview(key));
                self.ci.insert(key.clone(), client);
            }
        }

        for (key, client) in &mut self.ci {
            if let Some(link) = self.runtime.links.get(key) {
                client.label.clone_from(&link.label);
                // The same CI (the key is its fingerprint) at a new
                // address; the snapshot that follows resyncs every view.
                if let Some(endpoint) = link.endpoint()
                    && client.endpoint != *endpoint
                {
                    client.endpoint = endpoint.clone();
                }
            }
        }
        if tasks.is_empty() {
            Task::none()
        } else {
            Task::batch(tasks)
        }
    }

    /// What a runner's CI answered, or what the user did in its views.
    pub(super) fn apply_ci(&mut self, key: RunnerKey, message: CiMsg) -> Task<Message> {
        match message {
            CiMsg::OpenSession { view } => return self.open_session(&key, view),
            CiMsg::SessionOpened(result) => {
                return self.session_opened(&key, result);
            }
            CiMsg::OpenLink(url) => return self.open_doc_link(&url),
            CiMsg::DocAct {
                request:
                    CiRequest::DocRefine {
                        ref repo, number, ..
                    },
                ..
            } => {
                self.refining = Some((key.clone(), repo.clone(), number));
            }
            // A Refine the CI took leaves nothing to keep of its review; a
            // comment it took leaves an empty box, a refused one its text.
            CiMsg::DocActed { ref result, .. } => {
                if let Some(refined) = self.refining.take()
                    && result.is_ok()
                {
                    self.reviews.remove(&refined);
                }
                if let Some(popout) = &mut self.ticket
                    && std::mem::take(&mut popout.comment_sent)
                    && result.is_ok()
                {
                    popout.comment = iced::widget::text_editor::Content::new();
                }
            }
            _ => {}
        }
        let Some(client) = self.ci.get_mut(&key) else {
            return Task::none();
        };
        match message {
            CiMsg::Overview(result) => {
                let asked = client.overview_arrived(&key, result.map(|overview| *overview));
                // A channel that went took its transcripts with it.
                let views = self.reconcile_transcripts(&key);
                Task::batch([asked, views, self.refresh_directory()])
            }
            CiMsg::Pipelines {
                view,
                older,
                result,
            } => {
                client.pipelines_arrived(view, older, result);
                Task::none()
            }
            CiMsg::Pipeline {
                repo,
                number,
                result,
            } => client.pipeline_arrived(&key, repo, number, result),
            CiMsg::LoadOlder { view } => client.ask_pipelines(&key, view, true),
            CiMsg::OpenJob { view, number, job } => {
                let job = JobRef { view, number, job };
                let asked = client.open_job(&key, job.clone());
                // The job's tab, after its channel's, in front.
                let shown =
                    self.apply_page(Message::PageShow(page::PageView::Job(key.clone(), job)));
                Task::batch([asked, shown])
            }
            CiMsg::Transcript {
                view,
                number,
                job,
                result,
            } => {
                let closed = client.transcript_arrived(&JobRef { view, number, job }, result);
                Task::batch([closed, self.reconcile_transcripts(&key)])
            }
            CiMsg::CloseTranscript { view, number, job } => {
                let closed = client.close_job(&JobRef { view, number, job });
                Task::batch([closed, self.reconcile_transcripts(&key)])
            }
            CiMsg::Toggle { view, number } => {
                if let Some(state) = client.views.get_mut(&view) {
                    state.toggle(number);
                }
                Task::none()
            }
            CiMsg::Rerun { view, number } => client.act(&key, view, number, false),
            CiMsg::Cancel { view, number } => client.act(&key, view, number, true),
            CiMsg::Acted {
                view,
                number,
                cancel,
                result,
            } => {
                if let Some(state) = client.views.get_mut(&view) {
                    state.acted(number, cancel, result);
                }
                // A rerun shows up as a queued event in the next overview,
                // which is asked for now rather than at the next tick.
                if client.overview_pending {
                    client.overview_again = true;
                    Task::none()
                } else {
                    client.ask_overview(&key)
                }
            }
            CiMsg::Docs { view, result } => client.docs_arrived(&key, view, result),
            CiMsg::Shown {
                view,
                number,
                result,
            } => {
                client.shown_arrived(view, number, result);
                Task::none()
            }
            CiMsg::DocAct { view, request } => client.doc_act(&key, view, request),
            CiMsg::DocActed { view, result } => client.doc_acted(&key, view, result),
            CiMsg::Reevaluate { view, number } => client.reevaluate(&key, view, number),
            CiMsg::Reevaluated {
                view,
                number,
                result,
            } => client.reevaluated(&key, view, number, result),
            CiMsg::RunsOnEdited { view, number, text } => {
                if let Some(state) = client.plans.get_mut(&view) {
                    state.runs_on_input = Some((number, text));
                }
                Task::none()
            }
            CiMsg::AskPick {
                id,
                question,
                option,
            } => {
                client.pick(id, question, option);
                Task::none()
            }
            CiMsg::AskCustom { id, question, text } => {
                client.type_custom(id, question, text);
                Task::none()
            }
            CiMsg::AskSend { id } => client.send(&key, id),
            CiMsg::AskSent { id, result } => {
                client.sent(id, result);
                Task::none()
            }
            // Answered above: they need more of the editor than this client.
            CiMsg::OpenSession { .. } | CiMsg::SessionOpened(_) | CiMsg::OpenLink(_) => {
                Task::none()
            }
        }
    }

    /// The clock: every CI runner's overview, which is what notices a new
    /// channel and keeps the Runners tab current.
    pub(super) fn poll_ci(&mut self) -> Task<Message> {
        let tasks: Vec<Task<Message>> = self
            .ci
            .iter_mut()
            .map(|(key, client)| client.ask_overview(key))
            .collect();
        Task::batch(tasks)
    }

    /// Whether something on screen counts seconds: the page shows a channel
    /// with a running pipeline or job, or a job of such a channel. The
    /// one-second clock runs only while this holds, since every tick redraws
    /// the window.
    pub(super) fn ci_clock_wanted(&self) -> bool {
        let (key, view) = match &self.page.view {
            _ if !self.page.open => return false,
            page::PageView::Channel(key, view) => (key, *view),
            page::PageView::Job(key, job) => (key, job.view),
            _ => return false,
        };
        self.ci
            .get(key)
            .and_then(|client| client.views.get(&view))
            .is_some_and(ChannelState::ticking)
    }

    /// The CI and view of the channel the open page shows.
    fn front_view(&self) -> Option<(RunnerKey, u64)> {
        match &self.page.view {
            page::PageView::Channel(key, view) if self.page.open => Some((key.clone(), *view)),
            _ => None,
        }
    }

    /// The channel the open page shows.
    fn front_channel(&mut self) -> Option<&mut ChannelState> {
        let (key, view) = self.front_view()?;
        self.ci.get_mut(&key)?.views.get_mut(&view)
    }

    /// Up and Down in front of a CI list move its cursor, and the list
    /// follows it.
    pub(super) fn step_front_ci_cursor(&mut self, step: isize) -> Task<Message> {
        let Some((_, view)) = self.front_view() else {
            return Task::none();
        };
        let Some(state) = self.front_channel() else {
            return Task::none();
        };
        state.step(step);
        let count = state.pipelines.len();
        let at = state.cursor.and_then(|cursor| {
            state
                .pipelines
                .iter()
                .position(|s| s.pipeline.number == cursor)
        });
        match at {
            Some(at) if count > 1 => iced::widget::operation::snap_to(
                list_id(view),
                scrollable::RelativeOffset {
                    x: None,
                    y: Some(at as f32 / (count - 1) as f32),
                },
            ),
            _ => Task::none(),
        }
    }

    /// A letter in front of a CI list: rerun, cancel or open the log of the
    /// pipeline under the cursor, the newest one while there is no cursor.
    pub(super) fn ci_shortcut(&mut self, shortcut: CiShortcut) -> Task<Message> {
        if let Some(task) = self.page_shortcut(shortcut) {
            return task;
        }
        let Some((runner, view)) = self.front_view() else {
            return Task::none();
        };
        let Some(state) = self
            .ci
            .get(&runner)
            .and_then(|client| client.views.get(&view))
        else {
            return Task::none();
        };
        let shown = match state.cursor {
            Some(cursor) => state.pipelines.iter().find(|s| s.pipeline.number == cursor),
            None => state.pipelines.first(),
        };
        let Some(pipeline) = shown.map(|s| &s.pipeline) else {
            return Task::none();
        };
        let number = pipeline.number;
        let message = match shortcut {
            CiShortcut::Rerun => CiMsg::Rerun { view, number },
            CiShortcut::Cancel if pipeline.finished.is_none() && pipeline.status == "running" => {
                CiMsg::Cancel { view, number }
            }
            CiShortcut::Cancel => return Task::none(),
            // The page's own letters, answered above where they apply.
            CiShortcut::Next
            | CiShortcut::Previous
            | CiShortcut::Approve
            | CiShortcut::Plan
            | CiShortcut::Left
            | CiShortcut::Right => {
                return Task::none();
            }
            CiShortcut::OpenLog => {
                let job = pipeline
                    .jobs
                    .iter()
                    .find(|job| Tone::of(&job.status) == Tone::Bad)
                    .or_else(|| pipeline.jobs.first());
                let Some(job) = job else {
                    return Task::none();
                };
                CiMsg::OpenJob {
                    view,
                    number,
                    job: job.name.clone(),
                }
            }
        };
        self.apply_ci(runner, message)
    }

    /// Enter in front of a CI list opens or closes the pipeline under its
    /// cursor.
    pub(super) fn toggle_front_ci_cursor(&mut self) -> Task<Message> {
        if let Some(state) = self.front_channel()
            && let Some(number) = state.cursor
        {
            state.toggle(number);
        }
        Task::none()
    }

    /// A pipeline of `repo`'s `channel` changed. The pipeline is asked for
    /// again when a view shows that channel, and the overview always: a
    /// change is how a new pipeline, channel or status shows up.
    pub(super) fn apply_ci_event(
        &mut self,
        key: &RunnerKey,
        repo: String,
        channel: String,
        number: u64,
    ) -> Task<Message> {
        let Some(client) = self.ci.get_mut(key) else {
            return Task::none();
        };
        let mut tasks = Vec::new();
        if client
            .repos
            .get(&repo)
            .is_some_and(|known| known.channels.contains_key(&channel))
        {
            tasks.push(client.ask_pipeline(key, repo, number));
        }
        if client.overview_pending {
            client.overview_again = true;
        } else {
            tasks.push(client.ask_overview(key));
        }
        Task::batch(tasks)
    }

    /// The runner's events resumed after a gap, and nothing says what was
    /// missed: every view loads what it shows again.
    pub(super) fn resync_ci(&mut self, key: &RunnerKey) -> Task<Message> {
        let Some(client) = self.ci.get_mut(key) else {
            return Task::none();
        };
        // Whatever was on its way belongs to the connection that ended.
        client.overview_pending = false;
        client.fetching.clear();
        let mut tasks = vec![client.ask_overview(key)];
        let shown: Vec<u64> = client
            .views
            .iter_mut()
            .filter(|(_, state)| state.loaded || state.loading)
            .map(|(view, state)| {
                state.loading = false;
                *view
            })
            .collect();
        for view in shown {
            tasks.push(client.ask_pipelines(key, view, false));
        }
        let plans: Vec<u64> = client.plans.keys().copied().collect();
        for view in plans {
            client.restart_docs(view);
            tasks.push(client.ask_docs(key, view));
        }
        tasks.push(self.reopen_ci_transcripts(key));
        Task::batch(tasks)
    }

    /// Asks again for every transcript a job tab shows, and joins each
    /// again once the CI answers: a CI that came back publishes what it
    /// keeps anew.
    pub(super) fn reopen_ci_transcripts(&mut self, key: &RunnerKey) -> Task<Message> {
        let Some(client) = self.ci.get_mut(key) else {
            return Task::none();
        };
        let mut asks = Vec::new();
        for (job, transcript) in &mut client.transcripts {
            *transcript = Transcript::default();
            if let Some(state) = client.views.get(&job.view) {
                asks.push((state.repo.clone(), job.clone()));
            }
        }
        let tasks: Vec<Task<Message>> = asks
            .into_iter()
            .map(|(repo, job)| client.ask_transcript(key, repo, job))
            .collect();
        self.terms
            .retain(|term, _| !matches!(term, TermRef::Job(ci, _) if ci == key));
        Task::batch(tasks)
    }

    /// Brings the views of CI `key`'s transcripts in line with its job tabs:
    /// one per transcript the CI named a session for and that has not
    /// failed, joined only to look. A transcript without a live route is a
    /// finished log.
    pub(super) fn reconcile_transcripts(&mut self, key: &RunnerKey) -> Task<Message> {
        let Some(client) = self.ci.get(key) else {
            return Task::none();
        };
        let wanted: Vec<(JobRef, term::Source, bool)> = client
            .transcripts
            .iter()
            .filter(|(_, transcript)| transcript.error.is_none())
            .filter_map(|(job, transcript)| {
                let session = transcript.session.clone()?;
                let live = transcript.live.as_ref().and_then(|live| {
                    let host = crate::transport::HostUser {
                        fingerprint: crate::transport::fingerprint(&live.host)?,
                        user: live.user.clone(),
                    };
                    let route = crate::transport::HostRoute {
                        routing: std::sync::Arc::clone(&self.routing),
                        host,
                    };
                    Some((route, live.terminal))
                });
                let finished = transcript.live.is_none();
                let source = term::Source::Ci {
                    endpoint: client.endpoint.clone(),
                    session,
                    live,
                };
                Some((job.clone(), source, finished))
            })
            .collect();
        self.terms.retain(|term, _| match term {
            TermRef::Job(ci, job) if ci == key => wanted.iter().any(|(want, ..)| want == job),
            _ => true,
        });
        let mut tasks = Vec::new();
        for (job, source, finished) in wanted {
            let view = TermRef::Job(key.clone(), job);
            if !self.terms.contains_key(&view) {
                tasks.push(self.start_view(view, source, kraxn_weida::Access::View, finished));
            }
        }
        Task::batch(tasks)
    }

    /// A transcript's view ended. One whose copy the CI withdrew is asked
    /// for again, which says whether the job's log is finished now; one that
    /// cannot be viewed says why in its tab.
    pub(super) fn transcript_ended(
        &mut self,
        key: &RunnerKey,
        job: &JobRef,
        why: Option<String>,
    ) -> Task<Message> {
        let Some(client) = self.ci.get_mut(key) else {
            return Task::none();
        };
        let Some(transcript) = client.transcripts.get_mut(job) else {
            return Task::none();
        };
        if let Some(why) = why {
            transcript.error = Some(why);
            return Task::none();
        }
        *transcript = Transcript::default();
        let Some(repo) = client.views.get(&job.view).map(|state| state.repo.clone()) else {
            return Task::none();
        };
        client.ask_transcript(key, repo, job.clone())
    }

    /// A warning glyph and the reason, while the CI does not answer and the
    /// view shows what it last reported: its last error, or a report older
    /// than a few rounds of the clock (a request to a CI that is gone waits
    /// for the redial rather than failing). The detail is on hover.
    fn stale<'a>(&'a self, client: &'a CiClient) -> Option<Element<'a, Message, Theme>> {
        let detail = match (&client.error, client.last_overview) {
            (Some(error), _) => error.clone(),
            (None, Some(at)) if at.elapsed() > STALE_AFTER => {
                format!("No answer for {}", duration(at.elapsed().as_secs()))
            }
            _ => return None,
        };
        let color = self.theme.readable(self.theme.hint());
        Some(tip(
            row![
                icon(glyph::WARNING, TEXT_SM, color),
                text("The CI does not answer: this is its last report")
                    .size(TEXT_SM)
                    .color(color),
            ]
            .spacing(SP_1)
            .align_y(Alignment::Center),
            detail,
        ))
    }

    /// The machines the CI runs jobs on: a table under a toolbar, like a
    /// channel's list. A row chooses its machine; the one at `cursor` is lit.
    fn runners_view<'a>(
        &'a self,
        runner: &'a RunnerKey,
        client: &'a CiClient,
        cursor: Option<usize>,
    ) -> Element<'a, Message, Theme> {
        let Some(overview) = &client.overview else {
            return unavailable(
                "Runners",
                client.error.as_deref().unwrap_or("Connecting to the CI."),
            );
        };
        let muted = self.theme.muted();
        let runners = overview
            .machines
            .iter()
            .filter(|machine| machine.kind == "runner");
        let online = runners
            .clone()
            .filter(|machine| !matches!(state_tone(&machine.status), Tone::Wait))
            .count();
        let mut toolbar = row![
            text("Runners").size(TEXT_MD),
            text(format!("{online} of {} online", runners.count()))
                .size(TEXT_SM)
                .color(muted),
            Space::new().width(Length::Fill),
        ]
        .spacing(SP_3)
        .align_y(Alignment::Center)
        .padding([SP_2, SP_4])
        .height(TOOLBAR_HEIGHT);
        if let Some(stale) = self.stale(client) {
            toolbar = toolbar.push(stale);
        }
        let head = |label: &'static str| text(label).size(TEXT_SM).color(muted);
        let mut table = column![
            row![
                Space::new().width(ICON_COLUMN),
                head("Machine").width(MACHINE_WIDTH),
                head("State").width(STATE_WIDTH),
                // Indented like the job links below it, whose padding is their
                // hover area.
                container(head("Running"))
                    .padding([0.0, SP_2])
                    .width(Length::FillPortion(2)),
                head("Labels").width(Length::FillPortion(1)),
            ]
            .spacing(SP_3)
        ]
        .spacing(SP_2)
        .padding(SP_4);
        let t = crate::style::Tokens::of(&self.theme);
        for (at, machine) in overview.machines.iter().enumerate() {
            let active = Some(at) == cursor;
            table = table.push(
                container(
                    button(self.machine_row(runner, client, machine))
                        .width(Length::Fill)
                        .padding([SP_1, 0.0])
                        .style(crate::style::row_entry_button(&t, active))
                        .on_press_with(move || Message::PageMachine(runner.clone(), at)),
                )
                .style(crate::style::row_highlight(&t, active)),
            );
        }
        let body = scroll::vertical(table)
            .width(Length::Fill)
            .height(Length::Fill);
        column![toolbar, rule::horizontal(1), body].into()
    }

    /// One machine: what kind it is, its name, its state, and what it is
    /// running, each job a link to its transcript.
    fn machine_row<'a>(
        &'a self,
        runner: &'a RunnerKey,
        client: &'a CiClient,
        machine: &'a MachineView,
    ) -> Element<'a, Message, Theme> {
        let muted = self.theme.muted();
        // What it runs: its jobs, each a link, and a live agent session.
        let session = client.overview.as_ref().and_then(|overview| {
            overview
                .sessions
                .iter()
                .find(|s| s.runner == machine.name && s.state.is_live())
        });
        let jobs: Element<'a, Message, Theme> = if machine.jobs.is_empty() && session.is_none() {
            // Indented like the links, whose padding is their hover area.
            container(text("Nothing").size(TEXT_SM).color(muted))
                .padding([0.0, SP_2])
                .into()
        } else {
            let mut running = row(machine
                .jobs
                .iter()
                .map(|job| self.machine_job(runner, client, job)))
            .spacing(SP_3)
            .align_y(Alignment::Center);
            if let Some(session) = session {
                let doc = session.doc.map(|n| format!(" #{n}")).unwrap_or_default();
                running = running.push(
                    container(
                        text(format!("{} {}{doc}", session.kind.name(), session.repo))
                            .size(TEXT_SM),
                    )
                    .padding([0.0, SP_2]),
                );
            }
            running.wrap().into()
        };
        let (kind, kind_tip) = if machine.kind == "windows-vm" {
            (glyph::VM, "Windows VM")
        } else {
            (crate::app::hosts::device_glyph(&machine.labels), "Runner")
        };
        let tone = state_tone(&machine.status);
        row![
            container(tip(icon(kind, ICON_SIZE, muted), kind_tip.to_owned())).width(ICON_COLUMN),
            text(machine.name.as_str())
                .size(TEXT_MD)
                .width(MACHINE_WIDTH),
            row![
                icon(glyph::DOT, DOT_SIZE, tone.color(&self.theme)),
                text(machine.status.as_str())
                    .size(TEXT_SM)
                    .color(tone.text(&self.theme)),
            ]
            .spacing(SP_2)
            .align_y(Alignment::Center)
            .width(STATE_WIDTH),
            container(jobs).width(Length::FillPortion(2)),
            // One line: a row's height is its glyph's, not its labels'.
            container(
                text(machine.labels.join(", "))
                    .size(TEXT_SM)
                    .color(muted)
                    .wrapping(Wrapping::None),
            )
            .clip(true)
            .width(Length::FillPortion(1)),
        ]
        .spacing(SP_3)
        .align_y(Alignment::Center)
        .into()
    }

    /// `<repo> #<n> <job>`: pressing it opens the job's transcript in its
    /// tab, after its channel's. A channel this editor does not know leaves
    /// plain text.
    fn machine_job<'a>(
        &'a self,
        runner: &'a RunnerKey,
        client: &'a CiClient,
        job: &'a MachineJob,
    ) -> Element<'a, Message, Theme> {
        let label = text(format!("{} #{} {}", job.repo, job.number, job.job)).size(TEXT_SM);
        let view = client
            .repos
            .get(&job.repo)
            .and_then(|repo| repo.channels.get(&job.channel))
            .copied()
            .filter(|view| client.views.contains_key(view));
        let Some(view) = view else {
            return label.into();
        };
        button(label)
            .padding([SP_1, SP_2])
            .style(link_style)
            .on_press_with(move || {
                Message::Ci(
                    runner.clone(),
                    CiMsg::OpenJob {
                        view,
                        number: job.number,
                        job: job.job.clone(),
                    },
                )
            })
            .into()
    }

    /// A channel: its toolbar over the list of its pipelines.
    fn channel_view<'a>(
        &'a self,
        runner: &'a RunnerKey,
        client: &'a CiClient,
        view: u64,
        state: &'a ChannelState,
    ) -> Element<'a, Message, Theme> {
        let muted = self.theme.muted();
        let mut toolbar = row![
            text(state.repo.as_str()).size(TEXT_MD).color(muted),
            icon(glyph::CHEVRON_RIGHT, TEXT_MD, muted),
            text(state.channel.as_str()).size(TEXT_MD),
            Space::new().width(Length::Fill),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center)
        .padding([SP_2, SP_4])
        .height(TOOLBAR_HEIGHT);
        if let Some(stale) = self.stale(client) {
            toolbar = toolbar.push(stale);
        }
        if let Some(notice) = &state.notice {
            let color = if notice.failed {
                self.theme.error()
            } else {
                muted
            };
            toolbar = toolbar.push(text(notice.text.as_str()).size(TEXT_SM).color(color));
        }
        if !state.pipelines.is_empty()
            && let Some(error) = &state.error
        {
            toolbar = toolbar.push(text(error.as_str()).size(TEXT_SM).color(self.theme.error()));
        }

        let queued: Vec<&'a QueuedView> = client
            .overview
            .iter()
            .flat_map(|overview| &overview.queued)
            .filter(|q| q.repo == state.repo && q.channel == state.channel)
            .collect();
        let body: Element<'a, Message, Theme> = if state.pipelines.is_empty() && queued.is_empty() {
            let why = match (&state.error, state.loaded) {
                (Some(error), _) => error.as_str(),
                (None, true) => "No pipelines in this channel yet.",
                (None, false) => "Loading pipelines.",
            };
            unavailable(&state.channel, why)
        } else {
            self.pipeline_list(runner, view, state, queued)
        };
        column![toolbar, rule::horizontal(1), body].into()
    }

    /// A job's tab: its toolbar (the channel it is in, a link back to it,
    /// and how the job runs or ran) over its transcript, read-only.
    pub(super) fn job_page<'a>(
        &'a self,
        runner: &'a RunnerKey,
        job: &'a JobRef,
    ) -> Element<'a, Message, Theme> {
        let Some(client) = self.ci.get(runner) else {
            return unavailable("CI", "This CI is not connected.");
        };
        let Some(state) = client.views.get(&job.view) else {
            return unavailable("CI", "This channel is gone.");
        };
        let muted = self.theme.muted();
        let view = job.view;
        let channel = tip(
            button(text(state.channel.as_str()).size(TEXT_MD))
                .padding([SP_1, SP_2])
                .style(link_style)
                .on_press_with(move || {
                    Message::PageShow(page::PageView::Channel(runner.clone(), view))
                }),
            "The channel's pipelines".to_owned(),
        );
        let mut toolbar = row![
            text(state.repo.as_str()).size(TEXT_MD).color(muted),
            icon(glyph::CHEVRON_RIGHT, TEXT_MD, muted),
            channel,
            icon(glyph::CHEVRON_RIGHT, TEXT_MD, muted),
            text(format!("#{}", job.number)).size(TEXT_MD).color(muted),
            text(job.job.as_str()).size(TEXT_MD),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center)
        .padding([SP_2, SP_4])
        .height(TOOLBAR_HEIGHT);
        let ran = state
            .pipelines
            .iter()
            .find(|shown| shown.pipeline.number == job.number)
            .and_then(|shown| shown.pipeline.jobs.iter().find(|j| j.name == job.job));
        if let Some(ran) = ran {
            let tone = Tone::of(&ran.status);
            toolbar = toolbar
                .push(Space::new().width(SP_2))
                .push(icon(
                    status_glyph(&ran.status),
                    ICON_SIZE,
                    tone.color(&self.theme),
                ))
                .push(
                    text(job_detail(ran, now()))
                        .size(TEXT_SM)
                        .color(tone.text(&self.theme))
                        .wrapping(Wrapping::None),
                );
        }
        toolbar = toolbar.push(Space::new().width(Length::Fill));
        if let Some(stale) = self.stale(client) {
            toolbar = toolbar.push(stale);
        }
        let body: Element<'a, Message, Theme> = match client.transcript_of(job) {
            Some(Ok(true)) => self.page_terminal(&TermRef::Job(runner.clone(), job.clone())),
            Some(Err(error)) => unavailable(&job.job, error),
            Some(Ok(false)) => unavailable(&job.job, "Opening the log."),
            None => unavailable(&job.job, "This log is closed."),
        };
        column![toolbar, rule::horizontal(1), body].into()
    }

    /// The pipelines of a channel, newest on top and separated by rules, the
    /// events still waiting for one above them, and at the end the button
    /// that loads older ones. A pipeline is one row that says how it went;
    /// an open one adds its jobs, why the failed ones failed, and what can
    /// be done about it.
    fn pipeline_list<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        state: &'a ChannelState,
        queued: Vec<&'a QueuedView>,
    ) -> Element<'a, Message, Theme> {
        responsive(move |size| {
            let now = now();
            // A wide window gets a list as wide as reads well, its times
            // within reach of its subjects, not across the screen.
            let size = Size::new(size.width.min(LIST_MAX_WIDTH), size.height);
            let mut list = column![].width(Length::Fill).max_width(LIST_MAX_WIDTH);
            // Newest first, like the pipelines under them.
            for (at, waiting) in queued.iter().rev().enumerate() {
                if at > 0 {
                    list = list.push(rule::horizontal(1));
                }
                list = list.push(self.queued_row(waiting, size, now));
            }
            for (at, shown) in state.pipelines.iter().enumerate() {
                if at > 0 || !queued.is_empty() {
                    list = list.push(rule::horizontal(1));
                }
                list = list.push(self.pipeline_entry(runner, view, state, at, shown, size, now));
            }
            if state.loaded && !state.exhausted {
                let older = button(text("Load older pipelines").size(TEXT_SM))
                    .padding([SP_1, SP_3])
                    .style(secondary_style);
                list = list.push(rule::horizontal(1)).push(
                    container(if state.loading {
                        older
                    } else {
                        older.on_press_with(move || {
                            Message::Ci(runner.clone(), CiMsg::LoadOlder { view })
                        })
                    })
                    .padding(SP_4),
                );
            }
            scroll::vertical(list)
                .id(list_id(view))
                .spacing(SP_1)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        })
        .into()
    }

    /// One pipeline: its row, and below it, when open, its jobs.
    #[allow(clippy::too_many_arguments)]
    fn pipeline_entry<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        state: &'a ChannelState,
        at: usize,
        shown: &'a Shown,
        size: Size,
        now: u64,
    ) -> Element<'a, Message, Theme> {
        let pipeline = &shown.pipeline;
        let open = state.is_open(at, pipeline);
        let number = pipeline.number;
        let cursor = state.cursor == Some(number);
        let t = crate::style::Tokens::of(&self.theme);
        // Who fixes a failed pipeline: the holder of an earlier pipeline of
        // the channel that failed the same job, else its own.
        let responsible = self
            .ci
            .get(runner)
            .filter(|_| pipeline.status == "failed")
            .and_then(|client| {
                let claims = client
                    .overview
                    .as_ref()
                    .map(|overview| overview.claims.as_slice())
                    .unwrap_or_default();
                let failed_of = |earlier: u64| {
                    state
                        .pipelines
                        .iter()
                        .find(|shown| shown.pipeline.number == earlier)
                        .map(|shown| failed_jobs(&shown.pipeline))
                        .unwrap_or_default()
                };
                let claim = zeughaus_link::responsible(
                    claims,
                    &pipeline.repo,
                    number,
                    &pipeline.channel,
                    &failed_jobs(pipeline),
                    failed_of,
                )?;
                Some((client, claim))
            });
        let row = container(
            button(self.pipeline_row(pipeline, open, size, now, responsible))
                .width(Length::Fill)
                .padding([SP_3, SP_4])
                .style(crate::style::row_entry_button(&t, true))
                .on_press_with(move || Message::Ci(runner.clone(), CiMsg::Toggle { view, number })),
        )
        .style(crate::style::row_highlight(&t, cursor));
        if !open {
            return row.into();
        }
        column![
            row,
            container(self.pipeline_detail(runner, view, state, shown, now)).padding(Padding {
                top: 0.0,
                right: SP_4,
                bottom: SP_4,
                left: SP_4 + ICON_COLUMN + SP_3,
            }),
        ]
        .into()
    }

    /// What a pipeline's row says: how it went, what it built and who
    /// started it, why it failed, and when.
    fn pipeline_row<'a>(
        &'a self,
        pipeline: &'a PipelineView,
        open: bool,
        size: Size,
        now: u64,
        responsible: Option<(&'a CiClient, &'a zeughaus_link::ClaimView)>,
    ) -> Element<'a, Message, Theme> {
        let theme = &self.theme;
        let muted = theme.muted();
        let tone = Tone::of(&pipeline.status);
        // Room for the subject: the pane less the icon, the times, the
        // padding and a closed pipeline's glyph per job, at the face's
        // advance (Comic Shanns Mono is monospaced).
        let pips = if open {
            0.0
        } else {
            pipeline.jobs.len() as f32 * (TEXT_MD + SP_1) + 2.0 * SP_2
        };
        let room = (size.width - ICON_COLUMN - TIME_COLUMN - 4.0 * SP_4 - pips).max(120.0);
        let chars = (room / (TEXT_MD * GLYPH_ADVANCE)) as usize;
        let subject = if pipeline.subject.is_empty() {
            pipeline.note.as_str()
        } else {
            pipeline.subject.as_str()
        };
        let mut title = row![
            text(format!("#{}", pipeline.number))
                .size(TEXT_MD)
                .color(muted)
                .wrapping(Wrapping::None),
            text(fit(subject, chars.saturating_sub(6)))
                .size(TEXT_MD)
                .wrapping(Wrapping::None),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center);
        if !open {
            title = title
                .push(Space::new().width(SP_2))
                .push(job_pips(theme, pipeline));
        }
        let trigger = self.trigger_line(
            &pipeline.event,
            &pipeline.git_ref,
            pipeline.sha.as_deref(),
            &pipeline.actor,
            chars,
        );
        let mut lines = column![title, trigger].spacing(SP_1);
        for job in pipeline
            .jobs
            .iter()
            .filter(|job| Tone::of(&job.status) == Tone::Bad)
        {
            lines = lines.push(self.cause_line(job, chars));
        }
        if let Some((client, claim)) = responsible {
            lines = lines.push(self.responsible_line(client, claim, pipeline.number, chars));
        }
        if let Some(load) = zeughaus_link::pipeline_load(pipeline) {
            lines = lines.push(
                row![
                    icon(glyph::WAITING, TEXT_SM, muted),
                    text(fit(&load, chars))
                        .size(TEXT_SM)
                        .color(muted)
                        .wrapping(Wrapping::None)
                ]
                .spacing(SP_1)
                .align_y(Alignment::Center),
            );
        }

        let elapsed = match pipeline.finished {
            Some(finished) if finished >= pipeline.created => duration(finished - pipeline.created),
            None if tone == Tone::Active => duration(now.saturating_sub(pipeline.created)),
            _ => String::new(),
        };
        let times = column![
            text(elapsed)
                .size(TEXT_SM)
                .color(tone.text(theme))
                .wrapping(Wrapping::None),
            tip(
                text(ago(pipeline.created, now))
                    .size(TEXT_SM)
                    .color(muted)
                    .wrapping(Wrapping::None),
                local(pipeline.created),
            ),
        ]
        .spacing(SP_1)
        .align_x(Alignment::End)
        .width(TIME_COLUMN);
        // A running pipeline breathes.
        let mut status = tone.color(theme);
        if pipeline.status == "running" {
            status = page::faded(status, 0.35 + 0.65 * page::pulse(page::phase()));
        }
        row![
            container(tip(
                icon(status_glyph(&pipeline.status), ICON_SIZE, status),
                pipeline.status.clone(),
            ))
            .width(ICON_COLUMN)
            .padding(Padding {
                top: 1.0,
                ..Padding::ZERO
            }),
            container(lines).width(Length::Fill).clip(true),
            times,
        ]
        .spacing(SP_3)
        .align_y(Alignment::Start)
        .into()
    }

    /// Who is responsible for a failed pipeline: the holder's role glyph in
    /// its agent's colour and `responsible: <holder>`, ` (holds #m)` when it
    /// holds an earlier one. A press brings the holder's tab to the front.
    fn responsible_line<'a>(
        &'a self,
        client: &'a CiClient,
        claim: &'a zeughaus_link::ClaimView,
        number: u64,
        chars: usize,
    ) -> Element<'a, Message, Theme> {
        let target = client.holder_target(claim);
        let agent = target
            .as_ref()
            .and_then(|(runner, terminal)| self.agent_at(runner, *terminal));
        let role = agent.map(|agent| agent.role).or_else(|| {
            let id = claim.holder.session?;
            let session = client.sessions().find(|s| s.id == id)?;
            Some(match session.kind {
                zeughaus_link::SessionKind::Plan => zeughaus_link::AgentRole::Plan,
                zeughaus_link::SessionKind::Master => zeughaus_link::AgentRole::Master,
            })
        });
        let color = agent.map_or(self.theme.accent(), |agent| {
            super::agents::agent_color(agent.state, &self.theme)
        });
        let mut words = format!("responsible: {}", claim.holder_text());
        let held = claim.subject.number();
        if held != number {
            words.push_str(&format!(" (holds #{held})"));
        }
        let line = row![
            icon(
                super::agents::role_glyph(role.unwrap_or_default()),
                TEXT_SM,
                color
            ),
            text(fit(&words, chars))
                .size(TEXT_SM)
                .color(color)
                .wrapping(Wrapping::None),
        ]
        .spacing(SP_1)
        .align_y(Alignment::Center);
        let pressed = button(line).padding(0).style(link_style);
        match target {
            Some((runner, terminal)) => tip(
                pressed.on_press(Message::RevealTerminal(runner, terminal)),
                "Bring the holder's tab to the front".to_owned(),
            ),
            None => pressed.into(),
        }
    }

    /// An event waiting for its pipeline: a clock, `Queued`, what it will
    /// build, and how long it has waited. It is no button: there is nothing
    /// to open yet.
    fn queued_row<'a>(
        &'a self,
        queued: &'a QueuedView,
        size: Size,
        now: u64,
    ) -> Element<'a, Message, Theme> {
        let muted = self.theme.muted();
        let room = (size.width - ICON_COLUMN - TIME_COLUMN - 4.0 * SP_4).max(120.0);
        let chars = (room / (TEXT_MD * GLYPH_ADVANCE)) as usize;
        let lines = column![
            text("Queued").size(TEXT_MD).color(muted),
            self.trigger_line(
                &queued.event,
                &queued.git_ref,
                queued.sha.as_deref(),
                &queued.actor,
                chars,
            ),
        ]
        .spacing(SP_1);
        let waited = tip(
            text(format!(
                "waiting {}",
                duration(now.saturating_sub(queued.received))
            ))
            .size(TEXT_SM)
            .color(muted)
            .wrapping(Wrapping::None),
            local(queued.received),
        );
        container(
            row![
                container(tip(
                    icon(glyph::WAITING, ICON_SIZE, muted),
                    "Queued: starts when the running pipeline of its ref ends".to_owned(),
                ))
                .width(ICON_COLUMN),
                container(lines).width(Length::Fill).clip(true),
                container(waited).width(TIME_COLUMN).align_x(Alignment::End),
            ]
            .spacing(SP_3)
            .align_y(Alignment::Start),
        )
        .padding([SP_3, SP_4])
        .into()
    }

    /// `<branch> <commit> <who>`, each behind its glyph: what started a
    /// pipeline or a queued event.
    fn trigger_line<'a>(
        &'a self,
        event: &str,
        git_ref: &str,
        sha: Option<&str>,
        actor: &str,
        chars: usize,
    ) -> Element<'a, Message, Theme> {
        let muted = self.theme.muted();
        let part = |glyph: char, words: String| {
            row![
                icon(glyph, TEXT_SM, muted),
                text(words)
                    .size(TEXT_SM)
                    .color(muted)
                    .wrapping(Wrapping::None)
            ]
            .spacing(SP_1)
            .align_y(Alignment::Center)
        };
        let (glyph, what) = match event {
            "tag" => (glyph::TAG, git_ref.to_owned()),
            "nightly" => (glyph::NIGHTLY, format!("nightly on {git_ref}")),
            _ => (glyph::BRANCH, git_ref.to_owned()),
        };
        let mut line = row![part(glyph, fit(&what, chars / 2))]
            .spacing(SP_3)
            .align_y(Alignment::Center);
        if let Some(sha) = sha {
            line = line.push(part(glyph::COMMIT, sha.get(..7).unwrap_or(sha).to_owned()));
        }
        // A nightly's actor is `nightly`, which the trigger already says.
        if !actor.is_empty() && actor != event {
            line = line.push(part(glyph::PERSON, actor.to_owned()));
        }
        line.into()
    }

    /// `<job>  <cause>` of a failed job, in the colour of a failure.
    fn cause_line<'a>(&'a self, job: &'a JobView, chars: usize) -> Element<'a, Message, Theme> {
        let tone = Tone::Bad.text(&self.theme);
        let cause = job.cause.clone().unwrap_or_else(|| failure_note(job));
        row![
            icon(glyph::ERROR, TEXT_SM, Tone::Bad.color(&self.theme)),
            text(job.name.as_str())
                .size(TEXT_SM)
                .color(tone)
                .wrapping(Wrapping::None),
            text(fit(&cause, chars.saturating_sub(job.name.len() + 4)))
                .size(TEXT_SM)
                .font(crate::fonts::TERMINAL)
                .color(tone)
                .wrapping(Wrapping::None),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center)
        .into()
    }

    /// An open pipeline: what can be done about it, its jobs, and for each
    /// failed job the end of its log.
    fn pipeline_detail<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        state: &'a ChannelState,
        shown: &'a Shown,
        now: u64,
    ) -> Element<'a, Message, Theme> {
        let pipeline = &shown.pipeline;
        let number = pipeline.number;
        let acting = state.acting.contains(&number);
        let rerun = action_button(glyph::RERUN, "Rerun");
        let mut actions = row![tip(
            if acting {
                rerun
            } else {
                rerun.on_press_with(move || {
                    Message::Ci(runner.clone(), CiMsg::Rerun { view, number })
                })
            },
            "Run this commit again as a new pipeline (R)".to_owned(),
        )]
        .spacing(SP_2)
        .align_y(Alignment::Center);
        if pipeline.finished.is_none() && pipeline.status == "running" {
            let cancel = action_button(glyph::STOP, "Cancel");
            actions = actions.push(tip(
                if acting {
                    cancel
                } else {
                    cancel.on_press_with(move || {
                        Message::Ci(runner.clone(), CiMsg::Cancel { view, number })
                    })
                },
                "Stop the running jobs and skip the rest (Shift+C)".to_owned(),
            ));
        }
        if !pipeline.note.is_empty() && !pipeline.subject.is_empty() {
            let color = match Tone::of(&pipeline.status) {
                Tone::Bad => self.theme.error(),
                _ => self.theme.muted(),
            };
            actions = actions.push(
                text(flatten(&pipeline.note, usize::MAX))
                    .size(TEXT_SM)
                    .color(color),
            );
        }
        let mut detail = column![actions].spacing(SP_3);
        if !shown.jobs.cards.is_empty() {
            detail = detail.push(
                scroll::horizontal(self.job_graph(runner, view, shown, now))
                    .spacing(SP_1)
                    .width(Length::Fill),
            );
        }
        for job in pipeline
            .jobs
            .iter()
            .filter(|job| Tone::of(&job.status) == Tone::Bad)
        {
            detail = detail.push(self.failure(runner, view, number, job));
        }
        detail.into()
    }

    /// Why a job failed: its cause, the end of its log as the CI kept it, and
    /// the button that opens the whole log.
    fn failure<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        number: u64,
        job: &'a JobView,
    ) -> Element<'a, Message, Theme> {
        let theme = &self.theme;
        let head = row![
            icon(glyph::ERROR, ICON_SIZE, Tone::Bad.color(theme)),
            text(format!("{} failed", job.name)).size(TEXT_MD),
            text(failure_note(job)).size(TEXT_SM).color(theme.muted()),
            Space::new().width(Length::Fill),
            tip(
                action_button(glyph::LOG, "Open log").on_press_with(move || {
                    Message::Ci(
                        runner.clone(),
                        CiMsg::OpenJob {
                            view,
                            number,
                            job: job.name.clone(),
                        },
                    )
                }),
                "The whole log in a tab of its own (L opens the first failed one)".to_owned(),
            ),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center);
        let mut block = column![head].spacing(SP_2);
        if let Some(excerpt) = job.excerpt.as_deref() {
            let lines = excerpt_lines(excerpt, job.cause.as_deref(), EXCERPT_LINES);
            if !lines.is_empty() {
                block = block.push(
                    container(
                        text(lines)
                            .size(TEXT_SM)
                            .font(crate::fonts::TERMINAL)
                            .wrapping(Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true)
                    .padding([SP_2, SP_3])
                    .style(|theme: &Theme| {
                        let palette = theme.extended();
                        container::Style {
                            background: Some(palette.background.weakest.color.into()),
                            text_color: Some(palette.background.base.text),
                            border: iced::Border {
                                color: palette.background.weak.color,
                                width: 1.0,
                                radius: RADIUS.into(),
                            },
                            ..container::Style::default()
                        }
                    }),
                );
            }
        }
        block.into()
    }

    /// A pipeline's jobs: the cables at the bottom, a card per job over
    /// them. Only the cards take input; a job with a tab is marked.
    fn job_graph<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        shown: &'a Shown,
        now: u64,
    ) -> Element<'a, Message, Theme> {
        let graph = &shown.jobs;
        let number = shown.pipeline.number;
        let mut layers: Vec<Element<'a, Message, Theme>> =
            Vec::with_capacity(graph.cards.len() + 1);
        layers.push(
            Cables::new(
                graph.size,
                &graph.cables,
                &graph.flowing,
                &graph.ports,
                self.theme.extended().background.strong.color,
                Tone::Active.color(&self.theme),
            )
            .into(),
        );
        let tabs = self.ci.get(runner).map(|client| &client.transcripts);
        for (job, &at) in shown.pipeline.jobs.iter().zip(&graph.cards) {
            let selected = tabs.is_some_and(|tabs| {
                tabs.keys()
                    .any(|open| open.view == view && open.number == number && open.job == job.name)
            });
            layers.push(
                pin(self.job_card(runner, view, number, job, selected, now))
                    .position(at)
                    .into(),
            );
        }
        stack(layers)
            .width(graph.size.width)
            .height(graph.size.height)
            .into()
    }

    /// A job's card: how its run went and its name, and under them how long
    /// it took and where, or what it waits for. Pressing it opens the job's
    /// log in its tab; a card whose log has a tab is marked.
    fn job_card<'a>(
        &'a self,
        runner: &'a RunnerKey,
        view: u64,
        number: u64,
        job: &'a JobView,
        selected: bool,
        now: u64,
    ) -> Element<'a, Message, Theme> {
        let theme = &self.theme;
        let tone = Tone::of(&job.status);
        let detail = job_detail(job, now);
        let card = row![
            icon(status_glyph(&job.status), ICON_SIZE, tone.color(theme)),
            column![
                text(job.name.as_str())
                    .size(TEXT_MD)
                    .wrapping(Wrapping::None),
                text(fit(&detail, CARD_CHARS))
                    .size(TEXT_SM)
                    .color(match tone {
                        Tone::Bad | Tone::Wait => tone.text(theme),
                        _ => theme.muted(),
                    })
                    .wrapping(Wrapping::None),
            ]
            .spacing(SP_1),
        ]
        .spacing(SP_2)
        .align_y(Alignment::Center);
        tip(
            button(card)
                .width(JOB_WIDTH)
                .height(JOB_HEIGHT)
                .padding([SP_2, SP_3])
                .clip(true)
                .style(move |theme: &Theme, status| tone.card(theme, status, selected))
                .on_press_with(move || {
                    Message::Ci(
                        runner.clone(),
                        CiMsg::OpenJob {
                            view,
                            number,
                            job: job.name.clone(),
                        },
                    )
                }),
            job_tip(job),
        )
    }
}

/// Codicons of the bundled Nerd Font, the chrome's one icon set.
pub(super) mod glyph {
    pub const PASS: char = '\u{ebb3}';
    pub const ERROR: char = '\u{ea87}';
    pub const RUNNING: char = '\u{ea77}';
    pub const PENDING: char = '\u{ebb5}';
    pub const WAITING: char = '\u{eb7c}';
    pub const SKIPPED: char = '\u{eabd}';
    pub const CANCELLED: char = '\u{eba5}';
    pub const BRANCH: char = '\u{ea68}';
    pub const TAG: char = '\u{ea66}';
    pub const NIGHTLY: char = '\u{eab0}';
    pub const COMMIT: char = '\u{eafc}';
    pub const PERSON: char = '\u{ea67}';
    pub const RERUN: char = '\u{ebc0}';
    pub const STOP: char = '\u{ead7}';
    pub const LOG: char = '\u{eb9d}';
    pub const CLOSE: char = '\u{ea76}';
    pub const VM: char = '\u{ea7a}';
    pub const CHEVRON_RIGHT: char = '\u{eab6}';
    pub const CHEVRON_DOWN: char = '\u{eab4}';
    pub const DOT: char = '\u{ea71}';
    pub const WARNING: char = '\u{ea6c}';
}

/// A glyph of the editor's face (its icons are Nerd Font glyphs), on a line
/// exactly `size` tall so a row of glyphs and words aligns.
fn glyph_text<'a>(glyph: char, size: f32) -> iced::widget::Text<'a, Theme> {
    text(glyph.to_string())
        .size(size)
        .line_height(iced::widget::text::LineHeight::Absolute(size.into()))
}

/// A glyph of the icon font in `color`.
fn icon<'a>(glyph: char, size: f32, color: Color) -> Element<'a, Message, Theme> {
    glyph_text(glyph, size).color(color).into()
}

/// What a status looks like: the glyph that tells it apart without colour.
fn status_glyph(status: &str) -> char {
    match status {
        "succeeded" => glyph::PASS,
        "failed" | "error" => glyph::ERROR,
        "running" | "starting" => glyph::RUNNING,
        "waiting" => glyph::WAITING,
        "skipped" | "no-jobs" => glyph::SKIPPED,
        "cancelled" => glyph::CANCELLED,
        _ => glyph::PENDING,
    }
}

/// The names of a pipeline's failed jobs.
fn failed_jobs(pipeline: &PipelineView) -> Vec<String> {
    pipeline
        .jobs
        .iter()
        .filter(|job| job.status == "failed")
        .map(|job| job.name.clone())
        .collect()
}

/// One small status glyph per job: a collapsed pipeline's jobs at a glance.
fn job_pips<'a>(theme: &Theme, pipeline: &'a PipelineView) -> Element<'a, Message, Theme> {
    row(pipeline.jobs.iter().map(|job| {
        let tone = Tone::of(&job.status);
        tip(
            icon(status_glyph(&job.status), TEXT_MD, tone.color(theme)),
            format!("{}: {}", job.name, job.status),
        )
    }))
    .spacing(SP_1)
    .into()
}

/// A job's note without the ` (#<n>)` the CI ends it with for the forge,
/// where it stands alone: inside its pipeline the number is said already.
fn note(job: &JobView) -> &str {
    let note = job.note.trim_end();
    note.strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" (#"))
        .filter(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(note, |(text, _)| text)
}

/// The second line of a job's card.
fn job_detail(job: &JobView, now: u64) -> String {
    let tone = Tone::of(&job.status);
    let took = match (job.started, job.finished) {
        (Some(started), Some(finished)) if finished >= started => {
            Some(duration(finished - started))
        }
        (Some(started), None) if tone == Tone::Active => {
            Some(duration(now.saturating_sub(started)))
        }
        _ => None,
    };
    // The runner a job runs on, without the image or machine after it.
    let place = job.place.split(',').next().unwrap_or_default().trim();
    // A set on its way in is what a pending or starting job does; a job that
    // ended says how it ended.
    if !matches!(tone, Tone::Good | Tone::Bad) {
        let receiving: Vec<&str> = job
            .transfers
            .iter()
            .filter(|t| t.finished.is_none())
            .map(|t| t.need.as_str())
            .collect();
        if !receiving.is_empty() {
            return flatten(&format!("receiving {}", receiving.join(", ")), NOTE_CHARS);
        }
    }
    match tone {
        Tone::Bad => failure_note(job),
        Tone::Good | Tone::Active => match took {
            Some(took) if !place.is_empty() => format!("{took} on {place}"),
            Some(took) => took,
            None => place.to_owned(),
        },
        Tone::Wait | Tone::Idle if !job.note.is_empty() => flatten(note(job), NOTE_CHARS),
        Tone::Wait | Tone::Idle => job.status.clone(),
    }
}

/// A job card's tooltip: everything the card has no room for.
fn job_tip(job: &JobView) -> String {
    let mut words = format!("{}: {}", job.name, job.status);
    if !job.place.is_empty() {
        words.push_str(&format!("\non {}", job.place));
    }
    if !job.note.is_empty() {
        words.push('\n');
        words.push_str(&flatten(note(job), usize::MAX));
    }
    words.push_str("\nPress to open its log");
    words
}

/// `exit 101 after 5s`, `timed out`, or the CI's note: how a job failed,
/// short.
fn failure_note(job: &JobView) -> String {
    let took = match (job.started, job.finished) {
        (Some(started), Some(finished)) if finished >= started => {
            format!(" after {}", duration(finished - started))
        }
        _ => String::new(),
    };
    match job.code {
        Some(code) => format!("exit {code}{took}"),
        None if !job.note.is_empty() => flatten(note(job), NOTE_CHARS),
        None => format!("{}{took}", job.status),
    }
}

/// The part of an excerpt worth showing: all of it when it fits in `limit`
/// lines, else from just before its cause line on, or its last lines when
/// it names no cause.
fn excerpt_lines(excerpt: &str, cause: Option<&str>, limit: usize) -> String {
    let lines: Vec<&str> = excerpt
        .lines()
        .map(str::trim_end)
        .skip_while(|line| line.is_empty())
        .collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |at| at + 1);
    let lines = &lines[..end];
    // The cause the CI reports may run on past its line: the line that
    // starts it is the one it starts with.
    let cause_at = cause.map(str::trim).and_then(|cause| {
        lines.iter().position(|line| {
            let line = line.trim();
            !line.is_empty() && (line.contains(cause) || cause.starts_with(line))
        })
    });
    let start = match cause_at {
        _ if lines.len() <= limit => 0,
        Some(at) => at.saturating_sub(EXCERPT_CONTEXT),
        None => lines.len() - limit,
    };
    lines[start..lines.len().min(start + limit)].join("\n")
}

/// `text` on one line, shortened to `limit` characters with an ellipsis.
fn fit(text: &str, limit: usize) -> String {
    let line = flatten(text, usize::MAX);
    if line.chars().count() <= limit.max(1) {
        return line;
    }
    let mut cut: String = line.chars().take(limit.saturating_sub(1).max(1)).collect();
    cut.push('\u{2026}');
    cut
}

/// A text button with a glyph in front of its words.
fn action_button<'a>(glyph: char, words: &'a str) -> button::Button<'a, Message, Theme> {
    icon_button(glyph, Some(words))
}

/// A button of the toolbar or a pipeline's actions: a glyph, and words
/// after it when there are any.
fn icon_button<'a>(glyph: char, words: Option<&'a str>) -> button::Button<'a, Message, Theme> {
    // No colour of its own: the glyph takes the button's text colour, which
    // follows the button's state.
    let mut content = row![glyph_text(glyph, TEXT_MD)]
        .spacing(SP_2)
        .align_y(Alignment::Center);
    if let Some(words) = words {
        content = content.push(text(words).size(TEXT_SM));
    }
    button(content)
        .padding([SP_1 + 1.0, SP_2])
        .height(BUTTON_HEIGHT)
        .style(secondary_style)
}

/// A quiet button: the background of the surface, a border that says it
/// can be pressed, and a step lighter under the pointer.
fn secondary_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended();
    let (background, border) = match status {
        button::Status::Hovered => (
            palette.background.weak.color,
            palette.background.strong.color,
        ),
        button::Status::Pressed => (
            palette.background.strong.color,
            palette.background.strong.color,
        ),
        button::Status::Active => (
            palette.background.weaker.color,
            palette.background.weak.color,
        ),
        button::Status::Disabled => (palette.background.base.color, palette.background.weak.color),
    };
    button::Style {
        background: Some(background.into()),
        text_color: match status {
            button::Status::Disabled => theme.muted(),
            _ => palette.background.base.text,
        },
        border: iced::Border {
            color: border,
            width: 1.0,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// A job named in the Runners table: link coloured, underlined by a
/// background under the pointer.
fn link_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended();
    let (background, text_color) = match status {
        button::Status::Hovered | button::Status::Pressed => (
            Some(palette.background.weak.color.into()),
            palette.background.base.text,
        ),
        _ => (None, Tone::Active.text(theme)),
    };
    button::Style {
        background,
        text_color,
        border: iced::Border {
            radius: RADIUS.into(),
            ..iced::Border::default()
        },
        ..button::Style::default()
    }
}

/// How a run went: the colour of a job card's outline and of a status word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Active,
    /// Held back: waiting for a runner or a workspace.
    Wait,
    Idle,
}

impl Tone {
    fn of(status: &str) -> Tone {
        match status {
            "succeeded" => Tone::Good,
            "failed" | "error" => Tone::Bad,
            "running" | "starting" => Tone::Active,
            "waiting" => Tone::Wait,
            _ => Tone::Idle,
        }
    }

    fn color(self, theme: &Theme) -> Color {
        let palette = theme.extended();
        match self {
            Tone::Good => palette.success.base.color,
            Tone::Bad => palette.danger.base.color,
            Tone::Active => palette.primary.base.color,
            Tone::Wait => palette.warning.base.color,
            Tone::Idle => theme.muted(),
        }
    }

    /// A status word: the hue made readable, since a border colour is too
    /// dark to read as text on a dark theme and too light on a light one; an
    /// idle one is plain secondary text.
    fn text(self, theme: &Theme) -> Color {
        match self {
            Tone::Idle => theme.muted(),
            _ => theme.readable(self.color(theme)),
        }
    }

    /// A job's card. Opaque, because the cables run under the cards, and a
    /// step lighter under the pointer so it reads as pressable. The card
    /// whose log is open is filled with a tint of the accent and keeps the
    /// outline of its status, so a running card stays told apart from it.
    fn card(self, theme: &Theme, status: button::Status, selected: bool) -> button::Style {
        let palette = theme.extended();
        let base = match status {
            button::Status::Hovered => palette.background.weak.color,
            button::Status::Pressed => palette.background.neutral.color,
            button::Status::Active | button::Status::Disabled => palette.background.weaker.color,
        };
        let background = if selected {
            iced::theme::palette::mix(base, palette.primary.base.color, 0.22)
        } else {
            base
        };
        let color = match (selected, self) {
            (true, Tone::Idle) => palette.primary.base.color,
            (false, Tone::Idle) => palette.background.strong.color,
            (_, tone) => tone.color(theme),
        };
        button::Style {
            background: Some(background.into()),
            text_color: palette.background.base.text,
            border: iced::Border {
                color,
                width: 1.0,
                radius: RADIUS.into(),
            },
            ..Default::default()
        }
    }
}

/// `45s`, `3m 12s`, `1h 05m`.
fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The colour family of a machine's state word: ready, working, or not
/// there for jobs.
fn state_tone(state: &str) -> Tone {
    match state {
        "ready" | "online" => Tone::Good,
        "booting" | "stopping" => Tone::Active,
        "offline" => Tone::Wait,
        _ => Tone::Idle,
    }
}

/// Seconds since the UNIX epoch, the clock `PipelineView.created` is read
/// against.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `just now`, `5m ago`, `3h ago`, `2d ago`.
fn ago(then: u64, now: u64) -> String {
    match now.saturating_sub(then) {
        0..60 => "just now".to_owned(),
        seconds @ 60..3600 => format!("{}m ago", seconds / 60),
        seconds @ 3600..86_400 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86_400),
    }
}

/// The local date and time of an epoch second, to the second.
fn local(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || format!("{seconds} s after the epoch"),
            |time| {
                time.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            },
        )
}

/// `content` with `words` in a bubble below it, styled as the tab bar's
/// tooltips are.
fn tip<'a>(
    content: impl Into<Element<'a, Message, Theme>>,
    words: String,
) -> Element<'a, Message, Theme> {
    let bubble = container(text(words).size(TEXT_SM))
        .padding([3, 6])
        .style(|theme: &Theme| {
            let style = iced_tabs::Catalog::tooltip(theme);
            container::Style {
                background: style.background,
                text_color: Some(style.text),
                border: style.border,
                ..container::Style::default()
            }
        });
    tooltip(content, bubble, tooltip::Position::Bottom)
        .gap(SP_1)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeughaus_link::TransferView;

    #[test]
    fn ago_steps_at_each_unit_boundary() {
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(100, 159), "just now");
        assert_eq!(ago(100, 160), "1m ago");
        assert_eq!(ago(0, 3599), "59m ago");
        assert_eq!(ago(0, 3600), "1h ago");
        assert_eq!(ago(0, 86_399), "23h ago");
        assert_eq!(ago(0, 86_400), "1d ago");
        // A runner's clock ahead of this one is not a negative age.
        assert_eq!(ago(500, 100), "just now");
    }

    #[test]
    fn an_excerpt_shows_its_cause_with_context_or_its_tail() {
        let excerpt = "a\nb\nc\nd\nerror[E0308]: mismatched types\n  --> x.rs:1\n\nerror: could not compile\n\n";
        // Two lines before the cause, then as many as fit.
        assert_eq!(
            excerpt_lines(excerpt, Some("error[E0308]: mismatched types"), 3),
            "c\nd\nerror[E0308]: mismatched types"
        );
        // A cause that runs on past its line is found by the line it starts
        // with.
        assert_eq!(
            excerpt_lines(excerpt, Some("error: could not compile `x` (lib)"), 3),
            "  --> x.rs:1\n\nerror: could not compile"
        );
        // Without a cause, the last lines, trailing blank ones dropped.
        assert_eq!(
            excerpt_lines(excerpt, None, 2),
            "\nerror: could not compile"
        );
        // A cause the excerpt does not hold falls back to the tail too.
        assert_eq!(
            excerpt_lines(excerpt, Some("panicked at"), 1),
            "error: could not compile"
        );
        // What fits is shown whole.
        assert_eq!(excerpt_lines("x\ny\n", Some("y"), 5), "x\ny");
    }

    #[test]
    fn a_job_note_drops_the_pipeline_number_and_keeps_other_parentheses() {
        let job = |note: &str| JobView {
            name: "publish".to_owned(),
            needs: Vec::new(),
            place: String::new(),
            status: "skipped".to_owned(),
            note: note.to_owned(),
            started: None,
            finished: None,
            code: None,
            cause: None,
            excerpt: None,
            assigned: None,
            transfers: Vec::new(),
            expected_secs: None,
            shared_with: None,
        };
        assert_eq!(
            note(&job("skipped: gate failed (#4)")),
            "skipped: gate failed"
        );
        assert_eq!(
            note(&job("waiting for runner atik")),
            "waiting for runner atik"
        );
        assert_eq!(note(&job("runner x (busy)")), "runner x (busy)");
        assert_eq!(note(&job("odd (#)")), "odd (#)");
    }

    fn job_with(name: &str, needs: &[&str], status: &str, transfers: Vec<TransferView>) -> JobView {
        JobView {
            name: name.to_owned(),
            needs: needs.iter().map(|need| (*need).to_owned()).collect(),
            place: "atik".to_owned(),
            status: status.to_owned(),
            note: String::new(),
            started: None,
            finished: None,
            code: None,
            cause: None,
            excerpt: None,
            assigned: None,
            transfers,
            expected_secs: None,
            shared_with: None,
        }
    }

    fn moving(need: &str, finished: Option<u64>) -> TransferView {
        TransferView {
            need: need.to_owned(),
            started: 10,
            finished,
            bytes: finished.map(|_| 5),
            moved: finished.map(|_| 2),
            error: None,
        }
    }

    fn pipeline_of(jobs: Vec<JobView>) -> PipelineView {
        PipelineView {
            repo: "r".to_owned(),
            number: 1,
            channel: "dev".to_owned(),
            event: "push".to_owned(),
            git_ref: "main".to_owned(),
            sha: None,
            actor: String::new(),
            subject: String::new(),
            status: "running".to_owned(),
            note: String::new(),
            created: 0,
            finished: None,
            jobs,
        }
    }

    /// Only the cable whose consumer still receives that producer's set
    /// flows; a finished transfer and a transfer of another need do not.
    #[test]
    fn only_a_cable_with_an_unfinished_transfer_of_its_producer_flows() {
        let graph = JobGraph::of(&pipeline_of(vec![
            job_with("a", &[], "succeeded", Vec::new()),
            job_with("b", &[], "succeeded", Vec::new()),
            job_with("c", &["a", "b"], "waiting", vec![moving("a", None)]),
            job_with("d", &["a"], "waiting", vec![moving("a", Some(12))]),
            job_with("e", &["b"], "waiting", vec![moving("a", None)]),
        ]));
        // Edges in the order the needs are listed: a->c, b->c, a->d, b->e.
        assert_eq!(graph.cables.len(), 4);
        assert_eq!(graph.flowing, vec![true, false, false, false]);
    }

    #[test]
    fn a_card_names_the_sets_it_is_still_receiving() {
        let receiving = job_with(
            "c",
            &["a", "b", "x"],
            "waiting",
            vec![moving("a", None), moving("x", Some(11)), moving("b", None)],
        );
        assert_eq!(job_detail(&receiving, 20), "receiving a, b");
        // A starting job shows it too.
        let starting = job_with("c", &["a"], "starting", vec![moving("a", None)]);
        assert_eq!(job_detail(&starting, 20), "receiving a");
        // A running or finished one does not: its place and time are the news.
        let running = job_with("c", &["a"], "running", vec![moving("a", Some(11))]);
        assert_eq!(job_detail(&running, 20), "atik");
        let failed = job_with("c", &["a"], "failed", vec![moving("a", None)]);
        assert!(!job_detail(&failed, 20).starts_with("receiving"));
    }

    #[test]
    fn fit_cuts_long_lines_with_an_ellipsis_and_keeps_short_ones() {
        assert_eq!(fit("short", 10), "short");
        assert_eq!(fit("exactly10!", 10), "exactly10!");
        assert_eq!(fit("a line that is too long", 10), "a line th\u{2026}");
        assert_eq!(fit("two\nlines", 20), "two lines");
    }

    /// The newest pipeline and running ones are open until the user closes
    /// them; any other opens on demand; the arrow keys walk the list.
    #[test]
    fn pipelines_open_by_default_toggle_and_take_the_cursor() {
        let pipeline = |number: u64, status: &str, finished: Option<u64>| PipelineView {
            repo: "r".to_owned(),
            number,
            channel: "dev".to_owned(),
            event: "push".to_owned(),
            git_ref: "main".to_owned(),
            sha: None,
            actor: String::new(),
            subject: String::new(),
            status: status.to_owned(),
            note: String::new(),
            created: 0,
            finished,
            jobs: Vec::new(),
        };
        let mut state = ChannelState::new("r", "dev");
        let newest = pipeline(9, "failed", Some(5));
        let running = pipeline(8, "running", None);
        let old = pipeline(7, "succeeded", Some(3));
        assert!(state.is_open(0, &newest));
        assert!(state.is_open(1, &running));
        assert!(!state.is_open(2, &old));
        state.toggle(9);
        state.toggle(7);
        assert!(!state.is_open(0, &newest));
        assert!(state.is_open(2, &old));
        state.toggle(7);
        assert!(!state.is_open(2, &old));

        // The arrow keys start at the top and stop at either end.
        state.pipelines = [newest, running, old].into_iter().map(Shown::new).collect();
        state.step(1);
        assert_eq!(state.cursor, Some(9));
        state.step(1);
        state.step(5);
        assert_eq!(state.cursor, Some(7));
        state.step(-1);
        assert_eq!(state.cursor, Some(8));
        state.step(-9);
        assert_eq!(state.cursor, Some(9));
    }

    /// A repository taken out of the runner's configuration leaves the tab
    /// bar with the next overview, and the channels that stay keep their
    /// views, so their tabs stay where they are.
    #[test]
    fn channels_the_overview_drops_lose_their_views_and_groups() {
        let listing = |channels: &[(&str, &str)]| CiOverview {
            channels: channels
                .iter()
                .map(|&(repo, channel)| zeughaus_link::ChannelView {
                    repo: repo.to_owned(),
                    channel: channel.to_owned(),
                    latest: 1,
                    status: "succeeded".to_owned(),
                    load: None,
                    responsible: None,
                })
                .collect(),
            machines: Vec::new(),
            queued: Vec::new(),
            platforms: Vec::new(),
            repos: Vec::new(),
            build: 0,
            sessions: Vec::new(),
            claims: Vec::new(),
            claude: None,
            asks: Vec::new(),
            hosts: Vec::new(),
        };
        let key = RunnerKey::new("sha256:ci");
        let mut client = CiClient::new(Endpoint("weida://ci/".to_owned()), "ci".to_owned());
        let _ = client.overview_arrived(
            &key,
            Ok(listing(&[
                ("griasdi", "main"),
                ("smoke", "cron"),
                ("smoke", "main"),
            ])),
        );
        let main = client.repos["griasdi"].channels["main"];
        assert_eq!(client.views.len(), 3);

        let _ = client.overview_arrived(&key, Ok(listing(&[("griasdi", "main")])));
        assert!(!client.repos.contains_key("smoke"));
        assert_eq!(client.views.keys().copied().collect::<Vec<_>>(), vec![main]);
        assert_eq!(client.repos["griasdi"].channels["main"], main);
    }
}

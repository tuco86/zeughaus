//! The editor application: the window's state, the messages it answers and
//! the surfaces it draws.
//!
//! [`App`] owns every field; the child modules are its responsibilities, and
//! each reaches those fields directly rather than through accessors it would
//! be the only caller of.

/// What the omp agents in the runners' terminals report, as glyphs, colours
/// and attention items.
#[cfg(not(target_arch = "wasm32"))]
mod agents;
/// The CI sections: the channels and pipelines of a runner's CI, and the
/// transcripts of their jobs.
#[cfg(not(target_arch = "wasm32"))]
mod ci;
/// The graph as the editor holds it: nodes, edges, node instances, and the
/// rules a wire has to pass.
mod graph;
/// The places Back and Forward walk, and the tree view of them.
#[cfg(not(target_arch = "wasm32"))]
mod history;
/// Which machine a tab or a card runs on, as a glyph.
#[cfg(not(target_arch = "wasm32"))]
mod hosts;
/// Arranging a graph in columns by depth.
mod layout;
/// What one node draws.
mod node_view;
/// The notices: the popout over the status bar's attention chip.
mod notices;
/// The Projects section of the tab bar and the project listing.
#[cfg(not(target_arch = "wasm32"))]
mod projects;
/// What a restarting editor leaves for the process that replaces it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod restore;
/// What the runtime reported: values, failures, feeds, particles.
mod runtime;
/// The graphs the runners hold: edits out, changes in.
#[cfg(not(target_arch = "wasm32"))]
mod sync;
/// The runner's terminals and the panes that show them.
#[cfg(not(target_arch = "wasm32"))]
mod terminal;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use iced::keyboard;
use iced::widget::{
    Column, Row, button, column, container, mouse_area, pane_grid, row, space, stack, text,
};
use iced::{Element, Event, Length, Point, Subscription, Task, Vector};
use iced_nodegraph::{
    EdgeStyle, NodeGraph, NodeStatus, NodeStyle, Pattern, PinInfo, PinRef, PinStyle,
    default_edge_style, default_node_style, default_pin_style, edge as ng_edge, input_not_occupied,
    node as ng_node,
};
// Particles are drawn from what the runtime delivered, and the wasm editor has
// no sync layer to hear it from.
#[cfg(not(target_arch = "wasm32"))]
use iced_nodegraph::{ParticleStyle, default_particle_style, particle};
use iced_palette::{get_filtered_command_index, is_toggle_shortcut};
#[cfg(not(target_arch = "wasm32"))]
use zeughaus_capture::CapturePlugin;
use zeughaus_core::{
    DomainPlugin, ExecutableNode, NodeDefinition, NodeId, PinKind, TypeConverters,
};
#[cfg(not(target_arch = "wasm32"))]
use zeughaus_core::{EdgeData, GraphDocument};
use zeughaus_flow::FlowPlugin;
use zeughaus_graph::GraphPlugin;
#[cfg(not(target_arch = "wasm32"))]
use zeughaus_llm::LlmPlugin;
use zeughaus_ml::MlPlugin;
use zeughaus_theme::Theme;
use zeughaus_transform::TransformPlugin;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use ci::page::{AttentionTarget, PageView};
use graph::{EditorEdge, EditorNode, NodeEdges, Wire, flow_reaches, wire_refusal};
use layout::auto_layout;
pub use node_view::PinVisual;
use node_view::{DisplayValue, NodeChrome, build_node_element, dim, is_display, pin_color};
#[cfg(not(target_arch = "wasm32"))]
use runtime::PARTICLE_SPEED;
use runtime::RuntimeView;
#[cfg(not(target_arch = "wasm32"))]
use terminal::MuxState;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use terminal::TermRef;

#[cfg(not(target_arch = "wasm32"))]
use crate::feed;
use crate::message::{GraphIds, Message};
use crate::palette;
use crate::workspace::{self, DropTarget, PaneRef, RunnerKey, Surface, TabRef, Workspace};

/// How long a status-bar hint stays. Long enough to read one sentence after
/// the drop that produced it, short enough that it is gone before the next
/// thing the user tries.
const HINT_LIFETIME: std::time::Duration = std::time::Duration::from_secs(3);
/// Height of the editor's own titlebar, which is also the tab strip's row
/// while the bar sits on top.
const TITLEBAR_HEIGHT: f32 = 30.0;
/// How far the pointer moves with the button held on the titlebar before
/// the press becomes a window drag. A click, or the second click of a
/// double-click, never moves the window.
const TITLEBAR_DRAG_THRESHOLD: f32 = 4.0;
/// Width of the tab sidebar while the bar sits at the left edge.
const SIDEBAR_WIDTH: f32 = 180.0;
/// Gap between the status bar's entries, and its side padding.
const STATUS_GAP: f32 = 16.0;

/// A node rename in progress: which node, and what has been typed so far.
struct Rename {
    node: NodeId,
    draft: String,
}

/// The one rename field; only one node is renamed at a time.
const RENAME_INPUT: iced::widget::Id = iced::widget::Id::new("node-rename");
/// The group rename field; only one group is renamed at a time.
const GROUP_RENAME_INPUT: iced::widget::Id = iced::widget::Id::new("group-rename");
/// The tab rename field; only one tab is renamed at a time.
const TAB_RENAME_INPUT: iced::widget::Id = iced::widget::Id::new("tab-rename");
/// Height of the strip a pane is dragged by.
const PANE_GRIP_HEIGHT: f32 = 18.0;

pub struct App {
    workspace: Workspace,
    /// What every widget, the graph, the tab bar and the terminals draw
    /// with. Cloned on every frame by [`App::theme`], which is why it is an
    /// `Arc` behind the scenes.
    theme: Theme,
    /// Every theme this window can switch to: the bundled pack, then the
    /// files under the state directory. The palette lists it and
    /// [`Message::SetTheme`] is resolved against it.
    themes: Vec<Theme>,
    // Editor state
    nodes: HashMap<NodeId, EditorNode>,
    node_order: Vec<NodeId>,
    edges: Vec<EditorEdge>,
    /// `edges` grouped by the nodes they touch, rebuilt whenever the edge set
    /// changes. What a node shows is read from the values on its own edges,
    /// and answering that by scanning every edge twice, for every node, on
    /// every arriving value is O(nodes x edges) at frame rate.
    edge_index: HashMap<NodeId, NodeEdges>,
    /// One node instance per node, for what a node knows about itself: the
    /// pins it declares, the settings it offers, the pins it derives from what
    /// is connected, and what it makes of a value typed into a setting.
    ///
    /// Never executed here. The runner is the only process that runs a graph,
    /// and everything on screen is what it reported.
    instances: HashMap<NodeId, Box<dyn ExecutableNode>>,
    selected: HashSet<NodeId>,
    /// The graph of the focused pane: where the palette spawns nodes and
    /// what an auto layout arranges. `NodeId(0)` while no graph pane has the
    /// focus. Editor-local: what one window looks at is not shared state.
    current_graph: NodeId,
    /// Camera per graph, shared by every pane showing it. A missing entry is
    /// the origin at zoom 1.
    cameras: HashMap<NodeId, (Point, f32)>,
    /// A graph this window just created or asked to open, focused as soon as
    /// a pane shows it: a runner answers with a snapshot, not at once.
    pending_graph_focus: Option<NodeId>,
    /// Nested containers opened as view tabs in a section no runner stands
    /// behind, where there is nobody to ask for a tab.
    local_views: Vec<NodeId>,

    plugins: Vec<Box<dyn DomainPlugin>>,
    catalog: Vec<NodeDefinition>,
    /// The palette's command list, built once from the catalog.
    ///
    /// The catalog is fixed at startup -- plugins are registered in `new` and
    /// never again -- while search filtering stays dynamic and reads this
    /// list. Building it per redraw would cost one `String` per catalog entry
    /// per keystroke and per sync poll.
    palette_commands: Vec<iced_palette::Command<Message>>,
    /// Which output type reaches which input type, directly or by conversion.
    /// Built from the plugins and asked whenever a wire is drawn, so the
    /// editor refuses exactly what the runner could not carry.
    converters: Arc<TypeConverters>,

    // What each node shows inline (node_id -> text or decoded frame)
    display_values: HashMap<NodeId, DisplayValue>,

    // Content size of nodes the user resized by dragging their corner grip.
    // Editor-local: a size is a per-user view preference, so it is deliberately
    // not part of the shared graph document.
    node_sizes: HashMap<NodeId, iced::Size>,

    // Edges whose endpoint nodes are not here yet wait until they arrive: a
    // document or a burst of changes can name an edge before the nodes it joins
    // (a node of an unknown type, or container pins not refreshed yet), and
    // dropping those left wires missing.
    #[cfg(not(target_arch = "wasm32"))]
    pending_edges: Vec<EdgeData>,

    // In-node settings (node_id -> setting name -> the text the user sees)
    node_settings: HashMap<NodeId, HashMap<String, String>>,

    /// What the window is showing, in logical pixels. Reported on opening
    /// and resizing; before the first window event, use the size `main`
    /// requests so palette placement has a valid viewport.
    window_size: iced::Size,
    #[cfg(not(target_arch = "wasm32"))]
    window_maximized: bool,
    /// Whether the window has the keyboard focus. Starts true: a window that
    /// just opened is the one the user opened.
    #[cfg(not(target_arch = "wasm32"))]
    window_focused: bool,
    /// Device pixels per logical pixel, asked for when the window opens and
    /// updated when it changes; terminal panes draw whole device pixels.
    scale_factor: f32,
    /// Where the pointer last was over the titlebar's drag region, and where
    /// a press there that has not become a window drag yet happened.
    titlebar_cursor: Point,
    titlebar_press: Option<Point>,

    // Status bar
    last_error: String,
    /// A sentence about something the editor just turned down, and when it was
    /// said. Shown in the status bar until [`HINT_LIFETIME`] has passed: a
    /// refused wire is worth one sentence and nothing more, and a notice that
    /// stays becomes furniture nobody reads.
    hint: Option<(String, iced::time::Instant)>,
    /// What the notice popout lists.
    notices: crate::notices::Notices,
    /// Whether the notice popout is open.
    #[cfg(not(target_arch = "wasm32"))]
    notice_popout: bool,
    /// Where the pointer is over the chip and the popout, and whether the
    /// palette pinned it.
    #[cfg(not(target_arch = "wasm32"))]
    notice_hover: notices::NoticeHover,
    /// The places the window showed, for Back and Forward.
    #[cfg(not(target_arch = "wasm32"))]
    history: crate::history::History<history::Place>,
    /// Whether the history tree is open, and the row under its keyboard.
    #[cfg(not(target_arch = "wasm32"))]
    history_open: bool,
    #[cfg(not(target_arch = "wasm32"))]
    history_cursor: usize,

    // Command palette state
    palette_open: bool,
    palette_input: String,
    palette_selected: usize,
    /// The node whose header currently shows a name field, if any.
    renaming: Option<Rename>,

    // True while applying a remote change, so it does not echo back as an edit.
    #[cfg(not(target_arch = "wasm32"))]
    applying_remote: bool,
    /// Where the lists of hosts and CIs come from: `local.json` and
    /// `zeughaus.toml`. Polled on the sync clock.
    #[cfg(not(target_arch = "wasm32"))]
    source_files: crate::prefs::SourceFiles,
    /// The routes to the hosts: this machine's daemon, the remotes, and the
    /// hosts the CIs list. A change of the first two is a new one.
    #[cfg(not(target_arch = "wasm32"))]
    routing: Arc<crate::transport::Routing>,
    /// The CI services to be connected to, as URLs that pin a peer.
    #[cfg(not(target_arch = "wasm32"))]
    ci_urls: Vec<String>,
    /// The user this editor runs as: whom its link to this machine's host
    /// reaches.
    #[cfg(not(target_arch = "wasm32"))]
    own_user: Option<String>,
    /// The user each other host opens its workspace for this editor as, by
    /// the host's fingerprint, once it said so.
    #[cfg(not(target_arch = "wasm32"))]
    host_users: BTreeMap<String, String>,
    /// The questions for a host's user on their way, by fingerprint. Abort
    /// on drop.
    #[cfg(not(target_arch = "wasm32"))]
    user_asks: BTreeMap<String, iced::task::Handle>,
    /// The number the next edit sent to a runner carries; a refusal names it.
    #[cfg(not(target_arch = "wasm32"))]
    next_edit_request: u64,
    /// What the runtime reported and what this editor holds about it: values,
    /// failures, feeds, particles. See [`RuntimeView`].
    runtime: RuntimeView,
    /// What a node said about a setting it refused, per setting key. Drawn
    /// under the field, so a rejected value does not sit there looking
    /// accepted.
    ///
    /// Filled from two directions: this window applying a setting locally, and
    /// the runtime reporting a refusal for a value some window pushed
    /// ([`zeughaus_link::RuntimeEvent::SettingRejected`]). They agree about
    /// what a refusal is, so they share the map; a snapshot or a lost runtime
    /// replaces it wholesale, and a local refusal that has not reached the
    /// runner yet is recorded again by the next keystroke.
    setting_errors: HashMap<NodeId, HashMap<String, String>>,
    /// Settings edits the runner has not seen yet. See [`crate::pending`].
    #[cfg(not(target_arch = "wasm32"))]
    pending: crate::pending::PendingEdits,
    /// Each host link's workspace attachment, while one is reachable. A host
    /// without one has an empty section and refuses every structural
    /// command.
    #[cfg(not(target_arch = "wasm32"))]
    mux: BTreeMap<RunnerKey, MuxState>,
    /// The terminal views this window shows: the host terminals its panes
    /// and the page show, and the CI transcripts its job tabs show.
    #[cfg(not(target_arch = "wasm32"))]
    terms: BTreeMap<TermRef, crate::term::LiveTerminal>,
    /// Each connected CI service as its section shows it, by the CI link's
    /// key (its fingerprint). Runner links have none.
    #[cfg(not(target_arch = "wasm32"))]
    ci: BTreeMap<RunnerKey, ci::CiClient>,
    /// The CI page over the workspace.
    #[cfg(not(target_arch = "wasm32"))]
    page: ci::page::Page,
    /// The hosts the CIs listed last, as handed to the routes.
    #[cfg(not(target_arch = "wasm32"))]
    directory: Vec<ci::DirectoryHost>,
    /// This machine's host link: where a project's shell opens and whose
    /// tabs draw no host glyph.
    #[cfg(not(target_arch = "wasm32"))]
    local_host: Option<RunnerKey>,
    /// The Projects section of the bar and the projects the Overview lists.
    #[cfg(not(target_arch = "wasm32"))]
    projects: projects::ProjectsUi,
    /// A terminal a runner just opened for this editor (an agent session),
    /// whose tab comes to the front once that runner's workspace shows it.
    #[cfg(not(target_arch = "wasm32"))]
    reveal: Option<(RunnerKey, zeughaus_workspace::TerminalId)>,
    /// A session a CI opened for this editor (the CI's key, the session's
    /// id), whose terminal becomes [`App::reveal`] once its runner runs it.
    #[cfg(not(target_arch = "wasm32"))]
    reveal_session: Option<(RunnerKey, u64)>,
    /// A plan session without a ticket this editor asked a CI for, which
    /// has no session yet: the CI's key and the repository.
    #[cfg(not(target_arch = "wasm32"))]
    opening_session: Option<(RunnerKey, String)>,
    /// The ticket popout over the workspace.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::app) ticket: Option<ci::TicketPopout>,
    /// The plan reviews being written, by CI, repository and ticket.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::app) reviews:
        std::collections::HashMap<(RunnerKey, String, u64), ci::ReviewDraft>,
    /// The review a Refine sent, until the CI has answered it: its draft
    /// goes once the CI took it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::app) refining: Option<(RunnerKey, String, u64)>,
    /// Running without a window (`zeughaus --headless`): nobody sits in front
    /// of a file dialog, and rfd would open one on the desktop of whoever
    /// started the process.
    #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
    headless: bool,
    /// The parts of a restore file that wait for their tabs and panes.
    #[cfg(not(target_arch = "wasm32"))]
    pending_restore: Option<restore::PendingRestore>,
    /// The release channel this editor follows (`editor.toml`).
    #[cfg(not(target_arch = "wasm32"))]
    channel: String,
    /// The newer build this editor staged, which a restart starts.
    #[cfg(not(target_arch = "wasm32"))]
    update_exe: Option<std::path::PathBuf>,
}

impl App {
    pub fn new() -> Self {
        // Capture and LLM plugins are native-only (DXGI capture, local model
        // host). The wasm editor designs graphs; native runners execute them.
        let plugins: Vec<Box<dyn DomainPlugin>> = vec![
            Box::new(TransformPlugin),
            Box::new(MlPlugin),
            Box::new(FlowPlugin),
            Box::new(GraphPlugin),
            #[cfg(not(target_arch = "wasm32"))]
            Box::new(CapturePlugin),
            #[cfg(not(target_arch = "wasm32"))]
            Box::new(zeughaus_db::DbPlugin),
            #[cfg(not(target_arch = "wasm32"))]
            Box::new(zeughaus_record::RecordPlugin),
            #[cfg(not(target_arch = "wasm32"))]
            Box::new(LlmPlugin),
            // Detached: a job node is drawn and configured here and executed
            // by a runner, so the plugin is registered for its catalog alone.
            Box::new(zeughaus_job::JobPlugin::detached()),
        ];
        let catalog: Vec<NodeDefinition> = plugins.iter().flat_map(|p| p.node_catalog()).collect();

        // The type-converter registry: the builtins plus each plugin's own,
        // which is what lets a wire cross from one plugin's types into
        // another's.
        let converters = Arc::new({
            let mut c = TypeConverters::with_builtins();
            for p in &plugins {
                p.register_converters(&mut c);
            }
            c
        });

        // The hosts and CIs this window connects to. With no host, this
        // window edits a local scratch graph, which is gone when the window
        // closes unless it is saved to a file.
        #[cfg(not(target_arch = "wasm32"))]
        let (source_files, sources) = crate::prefs::SourceFiles::load();

        // The bundled pack first, then what the user dropped into the state
        // directory: a file theme that takes a pack name loses, so a bundled
        // name means one thing on every machine.
        #[cfg(not(target_arch = "wasm32"))]
        let prefs = crate::prefs::load();
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut themes: Vec<Theme> = Theme::pack().to_vec();
        #[cfg(not(target_arch = "wasm32"))]
        themes.extend(crate::prefs::themes());
        // A remembered name nothing answers to -- a file theme deleted since,
        // a typo in the file -- leaves the default in place rather than
        // refusing to open the window.
        #[cfg(not(target_arch = "wasm32"))]
        let theme = themes
            .iter()
            .find(|theme| theme.name() == prefs.theme)
            .cloned()
            .unwrap_or_default();
        #[cfg(target_arch = "wasm32")]
        let theme = Theme::default();

        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut workspace = Workspace::new();
        #[cfg(not(target_arch = "wasm32"))]
        {
            workspace.placement = prefs.tabs.into();
        }

        // Nothing is attached yet: the runner's half of the palette is
        // filled in by the first workspace snapshot.
        let palette_commands =
            palette::build_commands(&catalog, &palette::RunnerState::default(), &themes);

        let mut app = Self {
            workspace,
            theme,
            themes,
            nodes: HashMap::new(),
            node_order: Vec::new(),
            edges: Vec::new(),
            edge_index: HashMap::new(),
            instances: HashMap::new(),
            selected: HashSet::new(),
            current_graph: NodeId(0),
            cameras: HashMap::new(),
            pending_graph_focus: None,
            local_views: Vec::new(),
            plugins,
            palette_commands,
            catalog,
            converters,
            display_values: HashMap::new(),
            node_sizes: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            pending_edges: Vec::new(),
            node_settings: HashMap::new(),
            window_size: crate::WINDOW_SIZE,
            #[cfg(not(target_arch = "wasm32"))]
            window_maximized: false,
            #[cfg(not(target_arch = "wasm32"))]
            window_focused: true,
            scale_factor: 1.0,
            titlebar_cursor: Point::ORIGIN,
            titlebar_press: None,
            last_error: String::new(),
            hint: None,
            notices: crate::notices::Notices::default(),
            #[cfg(not(target_arch = "wasm32"))]
            notice_popout: false,
            #[cfg(not(target_arch = "wasm32"))]
            notice_hover: notices::NoticeHover::default(),
            #[cfg(not(target_arch = "wasm32"))]
            history: crate::history::History::default(),
            #[cfg(not(target_arch = "wasm32"))]
            history_open: false,
            #[cfg(not(target_arch = "wasm32"))]
            history_cursor: 0,
            palette_open: false,
            renaming: None,
            palette_input: String::new(),
            palette_selected: 0,
            #[cfg(not(target_arch = "wasm32"))]
            applying_remote: false,
            #[cfg(not(target_arch = "wasm32"))]
            source_files,
            #[cfg(not(target_arch = "wasm32"))]
            routing: crate::transport::Routing::new(sources.local, sources.remotes),
            #[cfg(not(target_arch = "wasm32"))]
            ci_urls: sources.ci,
            #[cfg(not(target_arch = "wasm32"))]
            own_user: crate::transport::own_user(),
            #[cfg(not(target_arch = "wasm32"))]
            host_users: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            user_asks: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_edit_request: 1,
            // Nothing is known about a runtime until a runner link reports:
            // no values, no feed.
            runtime: RuntimeView::default(),
            setting_errors: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            pending: crate::pending::PendingEdits::new(),
            // No workspace until a host link is made.
            #[cfg(not(target_arch = "wasm32"))]
            mux: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            terms: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            ci: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            page: ci::page::Page::default(),
            #[cfg(not(target_arch = "wasm32"))]
            directory: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            local_host: None,
            #[cfg(not(target_arch = "wasm32"))]
            projects: projects::ProjectsUi::with_open(prefs.projects),
            #[cfg(not(target_arch = "wasm32"))]
            reveal: None,
            #[cfg(not(target_arch = "wasm32"))]
            reveal_session: None,
            #[cfg(not(target_arch = "wasm32"))]
            opening_session: None,
            #[cfg(not(target_arch = "wasm32"))]
            ticket: None,
            #[cfg(not(target_arch = "wasm32"))]
            reviews: std::collections::HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            refining: None,
            #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
            headless: false,
            #[cfg(not(target_arch = "wasm32"))]
            pending_restore: None,
            #[cfg(not(target_arch = "wasm32"))]
            channel: prefs.channel,
            #[cfg(not(target_arch = "wasm32"))]
            update_exe: None,
        };
        // Without a runner this window edits a scratch document, and a fresh
        // one opens on a canvas rather than on an empty tab bar. A restore
        // or a loaded file replaces it.
        #[cfg(not(target_arch = "wasm32"))]
        let scratch = app.routing.local().is_none() && app.routing.remotes().is_empty();
        #[cfg(target_arch = "wasm32")]
        let scratch = true;
        if scratch && let Some(graph) = app.create_graph("") {
            app.pending_graph_focus = Some(graph);
        }
        // No runner is known yet, so no CI section has anything to ask.
        let _ = app.sync_workspace();
        app
    }

    /// Marks this editor as windowless. See the `headless` field.
    #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
    pub fn set_headless(&mut self) {
        self.headless = true;
    }

    /// What a save or load does without a window: one sentence, no dialog.
    #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
    fn refuse_file_dialog(&mut self) -> Task<Message> {
        self.hint = Some((
            "file dialogs are off in headless mode".to_owned(),
            iced::time::Instant::now(),
        ));
        Task::none()
    }

    /// No runner, nothing to hold back.
    #[cfg(target_arch = "wasm32")]
    fn flush_pending(&mut self) {}

    /// Drops the status-bar hint once it has been on screen long enough.
    fn expire_hint(&mut self) {
        if self
            .hint
            .as_ref()
            .is_some_and(|(_, said)| said.elapsed() >= HINT_LIFETIME)
        {
            self.hint = None;
        }
    }

    /// The browser editor has no transport to a runner, so a structural
    /// change has nowhere to go. Unreachable while the chrome disables the
    /// buttons, and the honest answer if it ever is reached.
    #[cfg(target_arch = "wasm32")]
    fn send_topology(&mut self, _key: &RunnerKey, _command: zeughaus_workspace::TopologyCommand) {
        self.hint = Some((
            "the browser editor cannot change the shared workspace".to_owned(),
            iced::time::Instant::now(),
        ));
    }

    /// Whether anything is executing the graph and whether video is arriving,
    /// for the status bar.
    ///
    /// Worth permanent screen space: with no runtime connected every value on
    /// screen is a leftover nobody will refresh, and that explains away every
    /// otherwise surprising number. The frame total is there for the same
    /// reason one step further in -- a feed count alone looks identical whether
    /// frames are flowing or the stream has stalled, and a number that climbs
    /// is the difference.
    #[cfg(not(target_arch = "wasm32"))]
    fn runtime_segments(&self) -> Vec<String> {
        let links = self
            .runtime
            .links
            .values()
            .filter(|link| link.kind() == runtime::LinkKind::Host)
            .count();
        let mut segments = vec![match links {
            0 => "no host".to_string(),
            1 => "1 host".to_string(),
            n => format!("{n} hosts"),
        }];
        // Whether the graphs are the runners' current ones: a link that is
        // not attached leaves its graphs as they were last seen.
        if links > 0 {
            let attached = self
                .runtime
                .links
                .values()
                .filter(|link| link.kind() == runtime::LinkKind::Host && link.graph_live)
                .count();
            if attached != links {
                segments.push(format!("graph: {attached} of {links} attached"));
            }
        }
        // Whether values are arriving, not just whether a runner exists: the
        // event streams are what carry them, and a dropped one leaves
        // every number of that runner's graphs a leftover.
        if links > 0 {
            let live = self
                .runtime
                .links
                .values()
                .filter(|link| link.kind() == runtime::LinkKind::Host && link.traffic_live)
                .count();
            if live == links {
                segments.push("live".to_string());
            } else {
                segments.push(format!("reconnecting ({live} of {links} live)"));
            }
        }
        if !self.runtime.feeds.is_empty() {
            let feeds = self.runtime.feeds.len();
            let plural = if feeds == 1 { "" } else { "s" };
            segments.push(format!(
                "{feeds} feed{plural}, {} frames",
                self.runtime.frames_received
            ));
        }
        // Whether a workspace is reachable, said in its own words: a tab
        // showing a last-known layout looks exactly like a live one.
        if links > 0 {
            let attached = self
                .mux
                .iter()
                .filter(|(key, mux)| {
                    mux.attached
                        && self
                            .runtime
                            .links
                            .get(*key)
                            .is_some_and(|link| link.kind() == runtime::LinkKind::Host)
                })
                .count();
            if attached == links {
                segments.push("workspaces attached".to_string());
            } else {
                segments.push(format!("workspaces: {attached} of {links} attached"));
            }
        }
        segments
    }

    // The wasm editor has no sync layer, so it has no runtime to report on.
    #[cfg(target_arch = "wasm32")]
    fn runtime_segments(&self) -> Vec<String> {
        Vec::new()
    }

    /// The world point in the middle of what this window is showing.
    ///
    /// Where the palette puts a node, so it appears where the user is looking.
    /// The window size is tracked rather than assumed: a fixed 1280x800 guess
    /// puts every new node in the upper-left quadrant of a maximised window,
    /// far from the middle it is supposed to be at.
    fn viewport_center(&self) -> Point {
        let (position, zoom) = self.camera(self.current_graph);
        Point::new(
            self.window_size.width * 0.5 / zoom - position.x,
            self.window_size.height * 0.5 / zoom - position.y,
        )
    }

    /// A graph's camera: where its panes look and how close.
    fn camera(&self, graph: NodeId) -> (Point, f32) {
        self.cameras
            .get(&graph)
            .copied()
            .unwrap_or((Point::ORIGIN, 1.0))
    }

    fn palette_confirm(&mut self) -> Option<Message> {
        // The global key subscription emits PaletteConfirm on every Enter, even
        // when the palette is closed (the closure can't see our state). Guard
        // here so a stray Enter never spawns the index-0 catalog node.
        if !self.palette_open {
            return None;
        }
        let commands = &self.palette_commands;
        let original_idx =
            get_filtered_command_index(&self.palette_input, commands, self.palette_selected)?;

        let cmd = commands.get(original_idx)?;
        if let iced_palette::CommandAction::Message(msg) = &cmd.action {
            let msg = msg.clone();
            self.palette_close();
            Some(msg)
        } else {
            None
        }
    }

    fn palette_close(&mut self) {
        self.palette_open = false;
        self.palette_input.clear();
        self.palette_selected = 0;
    }

    /// Rebuilds the palette's command list.
    ///
    /// The catalog half is fixed at startup; the runner's half is not -- its
    /// detached terminals come and go with every workspace snapshot, and
    /// whether it can be held at all depends on an endpoint being known. Per
    /// snapshot, not per redraw: a structural change is rare, a redraw is not.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn rebuild_palette(&mut self) {
        // Never under an open palette: the selection is an index into this
        // list, and a snapshot arriving mid-search would move the entry the
        // next Enter runs. Opening it rebuilds first.
        if self.palette_open {
            return;
        }
        let runners = self
            .runtime
            .links
            .iter()
            .filter(|(_, link)| link.kind() == runtime::LinkKind::Host)
            .map(|(key, link)| palette::RunnerPalette {
                key: key.clone(),
                label: link.label.as_str(),
                detached: self.workspace.detached(key),
                reachable: true,
            })
            .collect();
        let pane_commands = self
            .workspace
            .focused_pane()
            .is_some_and(|pane| self.workspace.attached(&pane.runner));
        let listed = self.listed_projects();
        let commands = palette::build_commands(
            &self.catalog,
            &palette::RunnerState {
                runners,
                pane_commands,
                projects: listed
                    .iter()
                    .map(|p| (p.name.as_str(), p.origin.as_str()))
                    .collect(),
            },
            &self.themes,
        );
        self.palette_commands = commands;
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let front = self.workspace.active_tab().cloned();
        let placement = self.workspace.placement;
        let task = self.apply(message);
        let synced = self.sync_workspace();
        #[cfg(not(target_arch = "wasm32"))]
        let restored = if self.pending_restore.is_some() {
            let restored = self.finish_restore();
            let resynced = self.sync_workspace();
            Some(Task::batch([restored, resynced]))
        } else {
            None
        };
        // After the restore: a restored place is shown there, not recorded.
        #[cfg(not(target_arch = "wasm32"))]
        self.record_place();
        // The bar scrolls only when the front tab or the bar's edge changed,
        // never per frame; it runs after the view that holds the new front
        // tab has been laid out.
        let reveal = if self.workspace.active_tab() != front.as_ref()
            || self.workspace.placement != placement
        {
            iced_tabs::reveal_active()
        } else {
            Task::none()
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(restored) = restored {
            return Task::batch([task, synced, restored, reveal]);
        }
        // Most messages ask for nothing here, and a batch is a stream the
        // runtime polls whether or not it holds anything.
        if synced.units() + reveal.units() == 0 {
            task
        } else {
            Task::batch([task, synced, reveal])
        }
    }

    /// Brings the synthetic sections, a pending graph focus and
    /// `current_graph` in line with the document and the workspace.
    ///
    /// Runs after every message, because the answer can change under any of
    /// them: a graph created or deleted here or by a peer, a runner coming
    /// or going, a pane focused, a loaded file replacing every node. Doing
    /// it once here instead of at each of those sites is what keeps them
    /// from ever disagreeing. A selection from another graph is dropped
    /// because a delete would act on nodes the user can no longer see.
    ///
    /// The task is what the CI sections ask their runners for when one is
    /// new.
    fn sync_workspace(&mut self) -> Task<Message> {
        self.sync_synthetic_sections();
        #[cfg(not(target_arch = "wasm32"))]
        let asked = self.sync_ci_sections();
        #[cfg(target_arch = "wasm32")]
        let asked = Task::none();
        #[cfg(not(target_arch = "wasm32"))]
        self.reveal_opened_terminal();
        #[cfg(not(target_arch = "wasm32"))]
        self.resolve_watched_agents();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.sync_projects();
            self.track_board_moves();
        }
        if let Some(graph) = self.pending_graph_focus
            && ((self.workspace.show_graph(graph) && !self.awaits_runner_tab(graph))
                || !self.nodes.contains_key(&graph))
        {
            self.pending_graph_focus = None;
        }
        let target = self.workspace.focused_graph().unwrap_or(NodeId(0));
        if target != self.current_graph {
            self.current_graph = target;
            self.selected.clear();
        }
        asked
    }

    /// The sections no runner stands behind: without a runner every graph is
    /// local; with one, the graphs no runner's workspace shows are listed as
    /// not running, and the section is gone when there are none.
    fn sync_synthetic_sections(&mut self) {
        let nodes = &self.nodes;
        self.local_views
            .retain(|graph| nodes.get(graph).is_some_and(|node| node.is_container));
        #[cfg(not(target_arch = "wasm32"))]
        let store = !self.runtime.links.is_empty();
        #[cfg(target_arch = "wasm32")]
        let store = false;
        #[cfg(not(target_arch = "wasm32"))]
        if store {
            self.hand_over_views();
        }
        // A graph leaves this section only once a runner's tab shows it, or
        // while its runner's mux is still attaching (which would otherwise
        // flash it here); a graph its runner does not show stays reachable.
        let shown_elsewhere = |graph: NodeId| -> bool {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if self.workspace.runner_shows(graph) {
                    return true;
                }
                self.runner_of(graph)
                    .map(RunnerKey::new)
                    .is_some_and(|key| {
                        self.runtime.links.contains_key(&key) && !self.workspace.attached(&key)
                    })
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = graph;
                false
            }
        };
        let graphs: Vec<(NodeId, String)> = self
            .top_level_graphs()
            .filter(|node| node.is_container)
            .map(|node| node.id)
            .chain(self.local_views.iter().copied())
            .filter(|graph| !store || !shown_elsewhere(*graph))
            .filter_map(|graph| Some((graph, self.nodes.get(&graph)?.display_name.clone())))
            .collect();
        let (shown, hidden, label) = if store {
            (RunnerKey::offline(), RunnerKey::local(), "Not running")
        } else {
            (RunnerKey::local(), RunnerKey::offline(), "Local")
        };
        self.workspace.set_synthetic(hidden, "", None);
        let snapshot = (!store || !graphs.is_empty()).then(|| workspace::graph_snapshot(graphs));
        self.workspace.set_synthetic(shown, label, snapshot);
    }

    /// Whether `graph`'s runner is attached but its tab has not arrived yet:
    /// until it does, the graph is listed as not running, and a focus meant
    /// for it must wait for the runner's tab rather than settle there.
    fn awaits_runner_tab(&self, graph: NodeId) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.runner_of(graph)
                .is_some_and(|runner| self.workspace.attached(&RunnerKey::new(runner)))
                && !self.workspace.runner_shows(graph)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = graph;
            false
        }
    }

    /// Hands every nested view this window keeps to its graph's runner once
    /// that runner's workspace is attached: from then on the view is the
    /// runner's tab, shared with every editor. A view in front stays in
    /// front through the hand-over.
    #[cfg(not(target_arch = "wasm32"))]
    fn hand_over_views(&mut self) {
        let offline = RunnerKey::offline();
        let mut index = 0;
        while let Some(&view) = self.local_views.get(index) {
            let Some(key) = self
                .runner_of(view)
                .map(RunnerKey::new)
                .filter(|key| self.workspace.attached(key))
            else {
                index += 1;
                continue;
            };
            self.local_views.remove(index);
            let in_front = self.workspace.active_tab()
                == Some(&TabRef {
                    runner: offline.clone(),
                    tab: zeughaus_workspace::TabId(view.0),
                });
            if in_front {
                self.pending_graph_focus = Some(view);
            }
            if !self.workspace.runner_shows(view) {
                self.send_topology(
                    &key,
                    zeughaus_workspace::TopologyCommand::OpenGraph { graph: view.0 },
                );
            }
        }
    }

    /// Keeps every node where it is on screen while the sidebar moves in or
    /// out. The canvas origin shifts by the sidebar's width, so every camera
    /// moves the other way: `screen = origin + (world + position) * zoom`
    /// makes that `-dx / zoom` in camera units.
    fn pan_for_sidebar(&mut self) {
        let dx = match self.workspace.placement {
            iced_tabs::Placement::Left => SIDEBAR_WIDTH,
            iced_tabs::Placement::Top => -SIDEBAR_WIDTH,
        };
        for (position, zoom) in self.cameras.values_mut() {
            position.x -= dx / *zoom;
        }
    }

    /// The graphs among `panes`' surfaces, split into top-level ones (which
    /// closing deletes) and nested views (which closing only hides).
    fn graph_leaves(&self, surfaces: impl IntoIterator<Item = Surface>) -> (Vec<u64>, Vec<NodeId>) {
        let mut top = Vec::new();
        let mut nested = Vec::new();
        for surface in surfaces {
            let Surface::Graph(graph) = surface else {
                continue;
            };
            match self.nodes.get(&NodeId(graph)) {
                Some(node) if node.parent == NodeId(0) => top.push(graph),
                Some(_) => nested.push(NodeId(graph)),
                None => {}
            }
        }
        (top, nested)
    }

    /// What closing a tab or a pane does to the graphs it shows: a top-level
    /// graph is deleted, the way closing a shell ends it; a nested view in a
    /// section without a runner is only hidden. Returns whether the close
    /// still has to reach a runner.
    fn close_graphs(
        &mut self,
        runner: &RunnerKey,
        surfaces: Vec<Surface>,
    ) -> (bool, Task<Message>) {
        let (top, nested) = self.graph_leaves(surfaces);
        if runner.is_synthetic() {
            self.local_views.retain(|view| !nested.contains(view));
        }
        let task = if top.is_empty() {
            Task::none()
        } else {
            self.apply(Message::DeleteNodes(top))
        };
        (!runner.is_synthetic(), task)
    }

    /// Records what this window looks like under the state directory, so the
    /// next one opens the same way. Best effort: a preference that cannot be
    /// written is worth a line on stderr and nothing more.
    #[cfg(not(target_arch = "wasm32"))]
    fn save_prefs(&self) {
        crate::prefs::save(
            self.theme.name(),
            self.workspace.placement,
            self.projects.open.iter().cloned().collect(),
            &self.channel,
        );
    }

    /// Writes the restore file and closes the connections, then
    /// `RestartExec` starts `exe`, else the binary this editor was started
    /// from: the clean close of `CloseRequested` with a start in place of
    /// the exit. A binary that is not there is never started: the window
    /// keeps its connections instead.
    #[cfg(not(target_arch = "wasm32"))]
    fn restart(&mut self, exe: Option<std::path::PathBuf>) -> Task<Message> {
        let Some(exe) = exe
            .filter(|exe| exe.is_file())
            .or_else(crate::restart::remembered)
            .filter(|exe| exe.is_file())
        else {
            self.last_error = "restart failed: no binary of this editor to start".into();
            return Task::none();
        };
        self.flush_pending();
        let path = restore::path();
        match restore::write(&path, &self.restore_state()) {
            Ok(()) => Task::perform(crate::transport::shutdown(), move |()| {
                Message::RestartExec { exe, restore: path }
            }),
            Err(e) => {
                self.last_error = format!("restart failed: cannot write {}: {e}", path.display());
                Task::none()
            }
        }
    }

    fn apply(&mut self, message: Message) -> Task<Message> {
        // Held-back settings edits reach the runner before anything that reads
        // or changes the shared graph. A wire drawn onto a pin the runner does
        // not know about yet, or a node deleted before its own text ever
        // arrived, would leave a graph nobody can reconstruct. The typing
        // messages are of course exempt -- holding them back is the point.
        #[cfg(not(target_arch = "wasm32"))]
        if sync::observes_graph(&message) {
            self.flush_pending();
        }
        match message {
            Message::CycleTab(step) => {
                // The palette or a name field has the keyboard: the tab
                // behind it must not change under the user's typing.
                if self.palette_open
                    || self.workspace.renaming_tab.is_some()
                    || self.workspace.renaming_group.is_some()
                {
                    return Task::none();
                }
                #[cfg(not(target_arch = "wasm32"))]
                return self.cycle_bar(step);
                #[cfg(target_arch = "wasm32")]
                {
                    let order = self.workspace.tab_order();
                    let at = self
                        .workspace
                        .active_tab()
                        .and_then(|active| order.iter().position(|tab| tab == active));
                    if let Some(next) = workspace::cycle_index(order.len(), at, step) {
                        self.workspace.activate(order[next].clone());
                    }
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::ProjectTab(tab) => return self.project_tab(tab),
            #[cfg(not(target_arch = "wasm32"))]
            Message::OpenProject(origin) => return self.open_project(origin),
            #[cfg(not(target_arch = "wasm32"))]
            Message::ShowProject(origin) => return self.show_project(origin),
            #[cfg(not(target_arch = "wasm32"))]
            Message::DismissProject(origin) => return self.dismiss_project(origin),
            #[cfg(not(target_arch = "wasm32"))]
            Message::OpenChannelView(origin, channel) => {
                return self.open_channel_view(origin, channel);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::OpenProjectSearch => {
                let shown = self.apply_page(Message::PageShow(PageView::Overview));
                return Task::batch([
                    shown,
                    iced::widget::operation::focus(ci::page::PROJECT_SEARCH),
                ]);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::ProjectSearch(search) => {
                self.projects.search = search;
                // Enter opens the first project the search leaves.
                self.page.cursor = self.overview_items().len();
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::RefreshProjects => return self.ask_projects(true),
            #[cfg(not(target_arch = "wasm32"))]
            Message::ProjectsArrived(result) => self.projects_arrived(result),
            #[cfg(not(target_arch = "wasm32"))]
            Message::Onboard(origin, message) => return self.apply_onboard(origin, message),
            #[cfg(not(target_arch = "wasm32"))]
            Message::Ticket(message) => return self.apply_ticket(message),
            Message::Workspace(message) => {
                // A view in a project's group is this window's own.
                #[cfg(not(target_arch = "wasm32"))]
                if let workspace::Message::CloseTab(tab) = &message
                    && tab.runner.as_str() == RunnerKey::PROJECTS
                {
                    return self.close_project_tab(tab.tab);
                }
                // A tab brought to the front is what the user wants to see:
                // the page over it goes.
                #[cfg(not(target_arch = "wasm32"))]
                if matches!(
                    message,
                    workspace::Message::PressTab(_) | workspace::Message::NewShell(_)
                ) {
                    self.page.open = false;
                }
                // Closing what shows a top-level graph deletes the graph; a
                // synthetic section has no runner to tell.
                let mut closed = Task::none();
                match &message {
                    workspace::Message::CloseTab(tab) => {
                        let surfaces: Vec<Surface> = self
                            .workspace
                            .section(&tab.runner)
                            .and_then(|s| s.snapshot.tabs().find(|t| t.id == tab.tab))
                            .map(|t| t.root.leaves().into_iter().map(|(_, s)| s).collect())
                            .unwrap_or_default();
                        let (remote, task) = self.close_graphs(&tab.runner.clone(), surfaces);
                        if !remote {
                            return task;
                        }
                        closed = task;
                    }
                    workspace::Message::CloseFocused => {
                        if let Some(pane) = self.workspace.focused_pane().cloned() {
                            let surfaces = self.workspace.surface_of(&pane).into_iter().collect();
                            let (remote, task) = self.close_graphs(&pane.runner, surfaces);
                            if !remote {
                                return task;
                            }
                            closed = task;
                        }
                    }
                    // A tab that is one graph is named by the graph: the
                    // node's name reaches every editor and the runner's
                    // title follows it.
                    workspace::Message::RenameTabCommit => {
                        let graph = self
                            .workspace
                            .renaming_tab
                            .as_ref()
                            .and_then(|(tab, _)| self.workspace.single_graph(tab))
                            .filter(|graph| self.nodes.contains_key(graph));
                        if let Some(graph) = graph
                            && let Some((_, draft)) = self.workspace.renaming_tab.take()
                        {
                            let name = draft.trim();
                            if let Some(node) = self.nodes.get_mut(&graph)
                                && !name.is_empty()
                                && node.display_name != name
                            {
                                name.clone_into(&mut node.display_name);
                                #[cfg(not(target_arch = "wasm32"))]
                                self.push_rename(graph, name.to_owned());
                            }
                            return Task::none();
                        }
                    }
                    _ => {}
                }
                let focus_rename = match message {
                    workspace::Message::RenameGroupStart(..) => Some(GROUP_RENAME_INPUT),
                    workspace::Message::RenameTabStart(..) => Some(TAB_RENAME_INPUT),
                    _ => None,
                };
                let placement = self.workspace.placement;
                let update = self.workspace.update(message);
                if self.workspace.placement != placement {
                    self.pan_for_sidebar();
                    #[cfg(not(target_arch = "wasm32"))]
                    self.save_prefs();
                }
                if let Some(hint) = update.hint {
                    self.hint = Some((hint.to_owned(), iced::time::Instant::now()));
                }
                // Structural changes are the runners' to make.
                for (key, command) in update.commands {
                    self.send_topology(&key, command);
                }
                let renaming = self.workspace.renaming_group.is_some()
                    || self.workspace.renaming_tab.is_some();
                if let Some(input) = focus_rename
                    && renaming
                {
                    return Task::batch([
                        closed,
                        iced::widget::operation::focus(input.clone()),
                        iced::widget::operation::select_all(input),
                    ]);
                }
                return closed;
            }
            Message::NewGraph(key) => {
                // The offline section offers no control: a graph for a
                // runner that is not there would not run either.
                let runner = if key.is_synthetic() { "" } else { key.as_str() };
                if let Some(graph) = self.create_graph(runner) {
                    self.pending_graph_focus = Some(graph);
                }
            }
            Message::EdgeConnected { from, to } => {
                // iced_nodegraph normalizes on_connect to (output, input), so
                // `from` is always the output pin and `to` the input pin. A pin
                // on a container belongs to a boundary node inside it: edges in
                // the document always connect real nodes.
                let Some((from_node, from_pin)) =
                    self.resolve_boundary(NodeId(from.node_id), &from.pin_id, true)
                else {
                    return Task::none();
                };
                let Some((to_node, to_pin)) =
                    self.resolve_boundary(NodeId(to.node_id), &to.pin_id, false)
                else {
                    return Task::none();
                };
                self.connect_edge(from_node, from_pin, to_node, to_pin);
                // The Display node's source changed, so what it should be
                // watching changed with it.
                #[cfg(not(target_arch = "wasm32"))]
                return self.reconcile_runtime();
            }
            Message::EdgeDisconnected { from, to } => {
                let Some((from_node, from_pin)) =
                    self.resolve_boundary(NodeId(from.node_id), &from.pin_id, true)
                else {
                    return Task::none();
                };
                let Some((to_node, to_pin)) =
                    self.resolve_boundary(NodeId(to.node_id), &to.pin_id, false)
                else {
                    return Task::none();
                };
                self.disconnect_edge(from_node, from_pin, to_node, to_pin);
                #[cfg(not(target_arch = "wasm32"))]
                return self.reconcile_runtime();
            }
            Message::ConnectRefused { from, to } => {
                // The widget says which pair, never why: it only knows that
                // `can_connect` said no. Re-running the rules here is what
                // turns that into a sentence, and it is the same call, so the
                // reason cannot disagree with the refusal.
                if let Some(reason) = self.refusal_sentence(&from, &to) {
                    self.hint = Some((reason, iced::time::Instant::now()));
                }
            }
            Message::OpenGraph(raw_id) => {
                // Only a real container can be opened; a stale button of a
                // deleted container must not open a tab with nothing in it.
                let target = NodeId(raw_id);
                if !self
                    .nodes
                    .get(&target)
                    .is_some_and(|node| node.is_container)
                {
                    return Task::none();
                }
                if self.workspace.show_graph(target) {
                    return Task::none();
                }
                self.pending_graph_focus = Some(target);
                // A running graph's views are its runner's tabs, shared with
                // every editor; without one, this window keeps its own.
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(key) = self.runner_of(target).map(RunnerKey::new)
                    && self.workspace.attached(&key)
                {
                    self.send_topology(
                        &key,
                        zeughaus_workspace::TopologyCommand::OpenGraph { graph: raw_id },
                    );
                    return Task::none();
                }
                self.local_views.push(target);
            }
            Message::AutoLayout => {
                // Only this graph, and only by the wires it shows: an edge into
                // a subgraph is drawn on the container, so that is the endpoint
                // the layout has to rank by.
                let nodes: Vec<NodeId> = self
                    .node_order
                    .iter()
                    .filter(|id| {
                        self.nodes
                            .get(id)
                            .is_some_and(|node| node.parent == self.current_graph)
                    })
                    .copied()
                    .collect();
                let edges: Vec<(NodeId, NodeId)> = self
                    .edges
                    .iter()
                    .filter_map(|edge| {
                        let (from, _) = self.view_endpoint(
                            self.current_graph,
                            edge.from_node,
                            &edge.from_pin,
                            true,
                        )?;
                        let (to, _) = self.view_endpoint(
                            self.current_graph,
                            edge.to_node,
                            &edge.to_pin,
                            false,
                        )?;
                        Some((from, to))
                    })
                    .collect();
                for (id, position) in auto_layout(&nodes, &edges) {
                    if let Some(node) = self.nodes.get_mut(&id) {
                        node.position = position;
                    }
                    // A layout is a move like a drag: every window shows it.
                    #[cfg(not(target_arch = "wasm32"))]
                    self.push_move(id, position.x, position.y);
                }
            }
            Message::GroupMoved { node_ids, delta } => {
                // Fires once on drag release; persist the new positions.
                for raw_id in &node_ids {
                    let id = NodeId(*raw_id);
                    if let Some(node) = self.nodes.get_mut(&id) {
                        node.position =
                            Point::new(node.position.x + delta.x, node.position.y + delta.y);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(node) = self.nodes.get(&id) {
                        let (x, y) = (node.position.x, node.position.y);
                        self.push_move(id, x, y);
                    }
                }
            }
            Message::SelectionChanged(sel) => {
                self.selected = sel.into_iter().map(NodeId).collect();
            }
            Message::CloneNodes(ids) => {
                // Only the nodes the user selected: a container's contents come
                // with it, and cloning a selected child of a selected container
                // as well would duplicate it twice.
                let roots: Vec<NodeId> = ids
                    .iter()
                    .map(|raw_id| NodeId(*raw_id))
                    .filter(|id| self.nodes.contains_key(id))
                    .collect();
                let nested: HashSet<NodeId> =
                    roots.iter().flat_map(|id| self.descendants(*id)).collect();
                for root in roots {
                    if nested.contains(&root) {
                        continue;
                    }
                    self.clone_subtree(root, Vector::new(30.0, 30.0));
                }
            }
            Message::DeleteNodes(ids) => {
                // Edits still owed by a node that is about to go are dropped,
                // not committed: pushing a parameter onto a node the very next
                // edit deletes is work for nothing.
                #[cfg(not(target_arch = "wasm32"))]
                for raw_id in &ids {
                    let mut doomed = self.descendants(NodeId(*raw_id));
                    doomed.push(NodeId(*raw_id));
                    for id in doomed {
                        self.pending.take(id);
                    }
                }
                // What every other node still owes does go, before the document
                // changes shape underneath it.
                self.flush_pending();
                for raw_id in &ids {
                    let id = NodeId(*raw_id);
                    // The runner deletes a container's subtree with it, so this
                    // window has to as well or it would keep nodes no graph
                    // contains any more. One edit: the runner deletes the
                    // subtree.
                    #[cfg(not(target_arch = "wasm32"))]
                    self.push_delete(id);
                    let parent = self.nodes.get(&id).map(|node| node.parent);
                    let mut doomed = self.descendants(id);
                    doomed.push(id);
                    for id in doomed {
                        if self.renaming.as_ref().is_some_and(|r| r.node == id) {
                            self.renaming = None;
                        }
                        self.nodes.remove(&id);
                        self.node_order.retain(|n| *n != id);
                        // Before the edges go: every wire that touched this
                        // node carried particles nobody can draw any more.
                        #[cfg(not(target_arch = "wasm32"))]
                        for edge in self
                            .edges
                            .iter()
                            .filter(|e| e.from_node == id || e.to_node == id)
                        {
                            self.runtime.particles.remove(&edge.id);
                        }
                        self.edges.retain(|e| e.from_node != id && e.to_node != id);
                        self.instances.remove(&id);
                        self.node_settings.remove(&id);
                        self.setting_errors.remove(&id);
                        #[cfg(not(target_arch = "wasm32"))]
                        self.runtime
                            .rejection_seq
                            .retain(|(node, _), _| *node != id);
                        self.cameras.remove(&id);
                    }
                    // A deleted boundary node is a pin its container loses.
                    if let Some(parent) = parent {
                        self.refresh_container_pins(parent);
                    }
                }
                // Once, after every doomed node is gone: rebuilding the index
                // inside the loop made deleting a large container O(nodes x
                // edges).
                self.reindex_edges();
                // A deleted Display node's feed has nobody left to draw it.
                #[cfg(not(target_arch = "wasm32"))]
                return self.reconcile_runtime();
            }
            Message::CameraChanged {
                graph,
                position,
                zoom,
            } => {
                self.cameras.insert(NodeId(graph), (position, zoom));
            }
            // Palette
            Message::TogglePalette => {
                // Current before it is shown; see `rebuild_palette`.
                #[cfg(not(target_arch = "wasm32"))]
                self.rebuild_palette();
                self.palette_open = !self.palette_open;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.history_open = false;
                }
                if self.palette_open {
                    self.palette_input.clear();
                    self.palette_selected = 0;
                    // The palette lists the projects; a listing older than
                    // its cache is asked for again on the way.
                    #[cfg(not(target_arch = "wasm32"))]
                    return Task::batch([iced_palette::focus_input(), self.ask_projects(false)]);
                    #[cfg(target_arch = "wasm32")]
                    return iced_palette::focus_input();
                }
            }
            Message::PaletteInput(input) => {
                self.palette_input = input;
                self.palette_selected = 0;
            }
            Message::PaletteSelect(idx) => {
                self.palette_selected = idx;
                if let Some(msg) = self.palette_confirm() {
                    return self.update(msg);
                }
            }
            Message::PaletteConfirm => {
                if !self.palette_open {
                    // Enter in the history tree jumps to its row.
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.history_open {
                        return self.history_confirm();
                    }
                    // Enter outside the palette acts on the row under the
                    // CI page's cursor, unless the ticket popout lies over
                    // it: its editors take Enter themselves.
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.page.open && self.ticket.is_none() {
                        return self.apply_page(Message::PageEnter);
                    }
                    return Task::none();
                }
                if let Some(msg) = self.palette_confirm() {
                    return self.update(msg);
                }
            }
            Message::PaletteCancel => {
                self.palette_close();
            }
            Message::PaletteNavigate(idx) => {
                self.palette_selected = idx;
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::CiShortcut(shortcut) => {
                // The page behind the history tree does not move.
                if !self.palette_open && !self.history_open {
                    return self.ci_shortcut(shortcut);
                }
            }
            Message::KeyStep(step) => {
                if self.palette_open {
                    let count =
                        iced_palette::filter_commands(&self.palette_input, &self.palette_commands)
                            .len();
                    if count > 0 {
                        let at = (self.palette_selected as isize + step).rem_euclid(count as isize);
                        self.palette_selected = at as usize;
                        return crate::palette::reveal(
                            crate::palette::LIST_ID,
                            self.palette_selected,
                            count,
                        );
                    }
                    return Task::none();
                }
                #[cfg(not(target_arch = "wasm32"))]
                if self.history_open {
                    return self.history_step(step);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if self.page.open && !matches!(self.page.view, PageView::Channel(..)) {
                    return self.apply_page(Message::PageStep(step as i32));
                }
                #[cfg(not(target_arch = "wasm32"))]
                return self.step_front_ci_cursor(step);
            }
            #[cfg(not(target_arch = "wasm32"))]
            message @ (Message::TogglePage
            | Message::PageShow(_)
            | Message::PageStep(_)
            | Message::PageEnter
            | Message::PageOpen(_)
            | Message::PageCursor(_)
            | Message::PageMachine(..)
            | Message::PagePipeline(..)
            | Message::BoardSelect(..)
            | Message::ClaudeSignedIn(_)
            | Message::PageTerminal(..)) => {
                return self.apply_page(message);
            }
            Message::SpawnNode { type_id } => {
                if self.current_graph == NodeId(0) {
                    self.hint = Some((
                        "focus a graph pane to add nodes".to_owned(),
                        iced::time::Instant::now(),
                    ));
                    return Task::none();
                }
                let pos = self.viewport_center();
                self.spawn_node(&type_id, pos);
            }
            Message::SetTheme(name) => {
                // A name nothing answers to is a palette entry from a list
                // this window no longer holds, or a hand-written file: the
                // theme on screen stays rather than snapping to a default.
                if let Some(theme) = self.themes.iter().find(|theme| theme.name() == name) {
                    self.theme = theme.clone();
                    #[cfg(not(target_arch = "wasm32"))]
                    self.save_prefs();
                }
            }
            Message::NodeSettingChanged {
                node_id,
                key,
                value,
            } => {
                let id = NodeId(node_id);
                // What the runner still holds. The commit compares against it
                // rather than against the previous keystroke, which is what
                // makes a run of characters one change.
                let was = self.setting_or_default(id, &key);
                #[cfg(not(target_arch = "wasm32"))]
                self.pending.touch(id, &key, &was, Instant::now());
                self.apply_setting(id, &key, value);
                // Renaming a boundary renames its container's pin. View-local,
                // so it does not wait.
                if key == "name" {
                    self.refresh_boundary_owner(id);
                }
                // Without a runner there is nothing to hold back.
                #[cfg(target_arch = "wasm32")]
                self.settle_relations(id, &key, &was);
            }
            Message::RenameStart(raw) => {
                let id = NodeId(raw);
                if let Some(node) = self.nodes.get(&id) {
                    // A rename open on another node loses its draft: there is
                    // one field, and it follows the latest press.
                    self.renaming = Some(Rename {
                        node: id,
                        draft: node.display_name.clone(),
                    });
                    return Task::batch([
                        iced::widget::operation::focus(RENAME_INPUT),
                        iced::widget::operation::select_all(RENAME_INPUT),
                    ]);
                }
            }
            Message::RenameInput(input) => {
                if let Some(rename) = &mut self.renaming {
                    rename.draft = input;
                }
            }
            Message::RenameCommit => {
                let Some(Rename { node: id, draft }) = self.renaming.take() else {
                    return Task::none();
                };
                // A node deleted meanwhile, locally or by another window, takes
                // its rename with it.
                let Some(type_id) = self.nodes.get(&id).map(|node| node.type_id.clone()) else {
                    return Task::none();
                };
                // Nothing typed means the name the node was born with.
                let trimmed = draft.trim();
                let name = if trimmed.is_empty() {
                    self.catalog_name(&type_id)
                } else {
                    trimmed.to_owned()
                };
                if let Some(node) = self.nodes.get_mut(&id)
                    && node.display_name != name
                {
                    node.display_name.clone_from(&name);
                    #[cfg(not(target_arch = "wasm32"))]
                    self.push_rename(id, name);
                }
            }
            Message::Escape => {
                // The open notices go first: they lie over everything. The
                // history tree next: it lies over the page and the popout.
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if self.notice_popout {
                        self.close_notices();
                        return Task::none();
                    }
                    if self.history_open {
                        self.history_open = false;
                        return Task::none();
                    }
                }
                // Escape takes back the innermost thing first: an open
                // palette or rename, and only then the log beside a CI list.
                let claimed = self.palette_open
                    || self.renaming.is_some()
                    || self.workspace.renaming_group.is_some()
                    || self.workspace.renaming_tab.is_some()
                    || self.workspace.drag.is_some();
                self.palette_close();
                self.renaming = None;
                self.workspace.renaming_group = None;
                self.workspace.renaming_tab = None;
                self.workspace.drag = None;
                #[cfg(not(target_arch = "wasm32"))]
                if !claimed {
                    // The ticket popout lies over the page: it closes first.
                    if self.ticket.take().is_some() {
                        return Task::none();
                    }
                    return self.page_escape();
                }
                #[cfg(target_arch = "wasm32")]
                let _ = claimed;
            }
            #[cfg(not(target_arch = "wasm32"))]
            message @ (Message::NoticeHover(..)
            | Message::NoticeHoverEnd(_)
            | Message::ToggleNotices
            | Message::CloseNotices
            | Message::AttentionChip) => {
                return self.apply_notices(message);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Nav(msg) => return self.apply_nav(msg),
            Message::DismissNotice(id) => {
                self.notices.dismiss(id);
                self.close_empty_notices();
            }
            Message::DismissAllNotices => {
                self.notices.dismiss_all();
                self.close_empty_notices();
            }
            // The notice stays: what it is about is only looked at, not
            // answered.
            Message::OpenNotice(id) => {
                let target = self.notices.get(id).and_then(|n| n.open.clone());
                #[cfg(not(target_arch = "wasm32"))]
                self.close_notices();
                match target {
                    Some(crate::message::NoticeTarget::Terminal(key, terminal)) => {
                        #[cfg(not(target_arch = "wasm32"))]
                        return self.apply(Message::RevealTerminal(key, terminal));
                        #[cfg(target_arch = "wasm32")]
                        let _ = (key, terminal);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    Some(crate::message::NoticeTarget::CiPage(view)) => {
                        return self.apply_page(Message::PageShow(view));
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    Some(crate::message::NoticeTarget::Restart) => {
                        return self.apply(Message::Restart);
                    }
                    None => {}
                }
            }
            Message::NoticeTick => {
                if self.notices.expire(std::time::SystemTime::now()) {
                    self.close_empty_notices();
                }
            }
            Message::NodeTriggered { node_id } => {
                // The press has to reach the one process that executes this
                // node's graph, which is never this one. Pushed straight to
                // that host, so it works from any window, local or remote.
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let Some(route) = self
                        .link_of(NodeId(node_id))
                        .and_then(|(_, link)| link.route().cloned())
                    else {
                        self.hint = Some((
                            "no host executes this graph".to_owned(),
                            iced::time::Instant::now(),
                        ));
                        return Task::none();
                    };
                    return Task::perform(feed::trigger(route, node_id), |result| {
                        if let Err(e) = result {
                            eprintln!("[trigger] {e}");
                        }
                        Message::Tick
                    });
                }
                // The wasm editor has no sync layer, so it has nobody to ask.
                #[cfg(target_arch = "wasm32")]
                let _ = node_id;
            }
            Message::NodeResized { node_id, size } => {
                // View-local, so no edit: a size is what THIS user wants to
                // see, not part of the shared graph.
                self.node_sizes.insert(NodeId(node_id), size);
                // A drag only re-requests when it crosses a ladder tier; see
                // `feed::requested_box`.
                #[cfg(not(target_arch = "wasm32"))]
                return self.reconcile_runtime();
            }
            Message::WindowResized { size } => {
                // Only the palette reads it, and only when it spawns a node.
                self.window_size = size;
                #[cfg(not(target_arch = "wasm32"))]
                return iced::window::latest()
                    .and_then(iced::window::is_maximized)
                    .map(Message::WindowMaximized);
            }
            Message::WindowOpened { id, size } => {
                // The Dock has the process's tile by now; an icon handed to
                // AppKit any earlier does not reach it. See `crate::dock_icon`.
                #[cfg(target_os = "macos")]
                crate::dock_icon();
                let scale = iced::window::scale_factor(id).map(Message::WindowRescaled);
                return Task::batch([self.update(Message::WindowResized { size }), scale]);
            }
            Message::WindowRescaled(scale_factor) => self.scale_factor = scale_factor,
            Message::Tick => {
                // Re-rendering advances the widget's animation clock; the one
                // piece of state that ages on its own is the hint.
                self.expire_hint();
            }
            Message::SyncPoll => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    // The editor's only clock while it is idle: it notices
                    // changed lists of hosts and CIs, and a run of settings
                    // edits that has gone quiet reaches its host here.
                    let mut directory = Task::none();
                    if let Some(sources) = self.source_files.poll() {
                        self.ci_urls = sources.ci;
                        if !self
                            .routing
                            .made_from(sources.local.as_ref(), &sources.remotes)
                        {
                            // Every host link moves to the new routes, which
                            // are told what the CIs said of the hosts again.
                            self.routing =
                                crate::transport::Routing::new(sources.local, sources.remotes);
                            self.directory.clear();
                            directory = self.refresh_directory();
                        }
                    }
                    self.commit_settled();
                    self.expire_hint();
                    return Task::batch([directory, self.reconcile_runtime()]);
                }
            }
            Message::CloseRequested => {
                // The last thing this window does. A settings edit is held
                // back for the debounce, so closing right after typing has to
                // push it before the process ends or the runner never hears it.
                self.flush_pending();
                // The runner has to see this editor leave. A process that
                // exits with its QUIC connections open is, to the peer, one
                // that stopped answering: the control lease it held stays
                // attached until the idle timeout, and the next editor on
                // this machine types into a shell that will not take its
                // keys. A clean close is a CONNECTION_CLOSE, bounded by
                // weida's shutdown budget, and only then the exit.
                #[cfg(not(target_arch = "wasm32"))]
                {
                    return Task::perform(crate::transport::shutdown(), |()| Message::Exit);
                }
                #[cfg(target_arch = "wasm32")]
                return iced::exit();
            }
            // The window is undecorated, so the moves a system titlebar makes
            // are asked for here. `latest` because this process has one
            // window and never learns its id otherwise.
            Message::TitlebarPress => {
                self.titlebar_press = Some(self.titlebar_cursor);
            }
            Message::TitlebarMove(position) => {
                self.titlebar_cursor = position;
                if let Some(origin) = self.titlebar_press
                    && origin.distance(position) >= TITLEBAR_DRAG_THRESHOLD
                {
                    self.titlebar_press = None;
                    return iced::window::latest().and_then(iced::window::drag);
                }
            }
            Message::TitlebarRelease => self.titlebar_press = None,
            // A pointer that leaves the bar with the button still held is a
            // fast drag, not a click.
            Message::TitlebarExit => {
                if self.titlebar_press.take().is_some() {
                    return iced::window::latest().and_then(iced::window::drag);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::WindowResize(direction) => {
                return iced::window::latest()
                    .and_then(move |id| iced::window::drag_resize(id, direction));
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::WindowMinimize => {
                return iced::window::latest().and_then(|id| iced::window::minimize(id, true));
            }
            Message::WindowMaximize => {
                // The second click of a double-click is also a press: it must
                // not become a drag once the window is maximized.
                self.titlebar_press = None;
                return iced::window::latest().and_then(iced::window::toggle_maximize);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::WindowMaximized(maximized) => {
                self.window_maximized = maximized;
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::WindowFocused(focused) => {
                self.window_focused = focused;
            }
            // Ends the runtime rather than closing the window: a closed
            // window leaves the event loop spinning with nothing to draw.
            #[cfg(not(target_arch = "wasm32"))]
            Message::Exit => return iced::exit(),
            // A restart into the newest build this editor has.
            #[cfg(not(target_arch = "wasm32"))]
            Message::Restart => return self.restart(self.update_exe.clone()),
            #[cfg(unix)]
            Message::Reinstalled => return self.restart(None),
            #[cfg(not(target_arch = "wasm32"))]
            Message::RestartExec { exe, restore } => {
                let e = crate::restart::exec(&exe, &restore);
                self.last_error = format!("restart failed: {e}");
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::UpdateReady { build, exe } => {
                self.update_exe = Some(exe);
                self.raise(
                    Some("update".into()),
                    crate::notices::Severity::Info,
                    format!("Build {build} is ready"),
                    "Restart now to switch to it; the next start switches too.",
                    true,
                    Some(crate::message::NoticeTarget::Restart),
                );
            }
            // One of a runner's own terminals, shown in a tab or killed.
            // The answer is the next workspace snapshot, so nothing about the
            // structure is applied here.
            Message::AttachTerminal(key, terminal) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.workspace.expect_new_tab(&key);
                    self.send_topology(
                        &key,
                        zeughaus_workspace::TopologyCommand::AttachTerminal {
                            terminal,
                            target: zeughaus_workspace::AttachTarget::NewTab,
                        },
                    );
                }
                #[cfg(target_arch = "wasm32")]
                let _ = (key, terminal);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::RevealTerminal(key, terminal) => {
                // The tab it brings to the front would be under the page.
                self.page.open = false;
                let shown = self.workspace.section(&key).is_some_and(|section| {
                    section
                        .snapshot
                        .tabs()
                        .any(|tab| tab.root.terminals().any(|t| t == terminal))
                });
                if shown {
                    self.reveal = Some((key, terminal));
                } else {
                    return self.apply(Message::AttachTerminal(key, terminal));
                }
            }
            Message::CloseTerminal(key, terminal) => {
                #[cfg(not(target_arch = "wasm32"))]
                self.send_topology(
                    &key,
                    zeughaus_workspace::TopologyCommand::CloseTerminal { terminal },
                );
                #[cfg(target_arch = "wasm32")]
                let _ = (key, terminal);
            }
            Message::HoldRunner(key, held) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let Some(route) = self
                        .runtime
                        .links
                        .get(&key)
                        .and_then(|l| l.route().cloned())
                    else {
                        self.last_error = "no such host to hold".to_string();
                        return Task::none();
                    };
                    return Task::perform(feed::hold(route, held), Message::HoldReplied);
                }
                #[cfg(target_arch = "wasm32")]
                let _ = (key, held);
            }
            // Said where the palette says everything else it did: a hold is
            // worth one line, and the run count is what the next one changes.
            #[cfg(not(target_arch = "wasm32"))]
            Message::HoldReplied(reply) => {
                self.last_error = match reply {
                    Ok(reply) if reply.held => {
                        format!("runner held; {} run(s) still live", reply.live_runs)
                    }
                    Ok(reply) => format!("runner released; {} run(s) live", reply.live_runs),
                    Err(e) => e,
                };
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Activity(epoch, update) => self.apply_activity(epoch, update),
            #[cfg(not(target_arch = "wasm32"))]
            Message::HostUser(fingerprint, user) => {
                return self.host_user_learned(fingerprint, user);
            }
            // File dialogs are native-only (rfd). On wasm these are no-ops;
            // the runners hold the graphs instead.
            Message::SaveGraph => {
                #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
                if self.headless {
                    return self.refuse_file_dialog();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let Some(doc) = self
                        .top_level(self.current_graph)
                        .map(|graph| self.document_of(graph))
                    else {
                        self.hint = Some((
                            "no graph in focus to save".to_owned(),
                            iced::time::Instant::now(),
                        ));
                        return Task::none();
                    };
                    return Task::perform(
                        async move {
                            let file = rfd::AsyncFileDialog::new()
                                .set_title("Save Graph")
                                .add_filter("Zeughaus Graph", &["zgh"])
                                .add_filter("JSON", &["json"])
                                .save_file()
                                .await;
                            if let Some(handle) = file {
                                let json = serde_json::to_string_pretty(&doc).unwrap_or_default();
                                let _ = handle.write(json.as_bytes()).await;
                            }
                        },
                        |()| Message::PaletteCancel, // no-op after save
                    );
                }
            }
            Message::LoadGraph => {
                #[cfg(all(feature = "remote", not(target_arch = "wasm32")))]
                if self.headless {
                    return self.refuse_file_dialog();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    return Task::perform(
                        async {
                            let file = rfd::AsyncFileDialog::new()
                                .set_title("Load Graph")
                                .add_filter("Zeughaus Graph", &["zgh"])
                                .add_filter("JSON", &["json"])
                                .pick_file()
                                .await;
                            if let Some(handle) = file {
                                let bytes = handle.read().await;
                                if let Ok(doc) = serde_json::from_slice::<GraphDocument>(&bytes) {
                                    return Some(doc);
                                }
                            }
                            None
                        },
                        |doc| {
                            if let Some(d) = doc {
                                Message::GraphImported(d)
                            } else {
                                Message::PaletteCancel // no-op on cancel
                            }
                        },
                    );
                }
            }
            Message::GraphLoaded(doc) => {
                self.load_document(doc);
                // `load_document` stopped every feed; this reopens what the new
                // document asks for.
                #[cfg(not(target_arch = "wasm32"))]
                return self.reconcile_runtime();
            }
            Message::GraphImported(doc) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.import_document(doc);
                    return self.reconcile_runtime();
                }
                #[cfg(target_arch = "wasm32")]
                let _ = doc;
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Graph(key, epoch, event) => {
                if self
                    .runtime
                    .links
                    .get(&key)
                    .is_none_or(|link| link.graph_epoch != epoch)
                {
                    return Task::none();
                }
                return self.apply_graph_event(key, event);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::FeedFrame(frame) => {
                self.apply_feed_frame(frame);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Traffic(epoch, traffic) => {
                return self.apply_traffic(epoch, traffic);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Mux(epoch, event) => {
                return self.apply_mux(epoch, event);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::TermView(term, epoch, event) => {
                return self.apply_term_view(term, epoch, event);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::TerminalAction(pane, action) => {
                return self.apply_terminal_action(pane, action);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::Ci(key, message) => {
                return self.apply_ci(key, message);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Message::CiPoll => {
                return self.poll_ci();
            }
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message, Theme> {
        // Borderless window: the edge grips restore the resize borders the
        // system decorations would have provided. The browser has no window
        // to resize.
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.window_maximized {
                return self.workspace_view();
            }
            stack![self.workspace_view(), resize_frame()].into()
        }
        #[cfg(target_arch = "wasm32")]
        self.workspace_view()
    }

    fn window_radius(&self) -> f32 {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.window_maximized {
            return 10.0;
        }
        0.0
    }

    /// The window: the titlebar with the tab strip in it or a sidebar under
    /// it, the tab in front, the status line, and what a drag carries.
    fn workspace_view(&self) -> Element<'_, Message, Theme> {
        let strip = self.tab_strip();
        let (in_titlebar, sidebar) = match self.workspace.placement {
            iced_tabs::Placement::Top => (Some(strip), None),
            iced_tabs::Placement::Left => (None, Some(strip)),
        };

        // A CI view takes the place of the tab in front; the tab tree stays
        // beside it, where the view is a tab too.
        #[cfg(not(target_arch = "wasm32"))]
        let front = if self.page.open {
            self.page_view()
        } else {
            self.runner_tab_view()
        };
        #[cfg(target_arch = "wasm32")]
        let front = self.runner_tab_view();
        let body: Element<'_, Message, Theme> = match sidebar {
            Some(sidebar) => row![sidebar, front]
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            None => front,
        };
        let body = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|theme: &Theme| container::Style {
                background: Some(theme.extended().background.base.color.into()),
                ..Default::default()
            });
        // The ticket popout lies over the workspace, the history tree and
        // the notices over it, and the palette over all of them.
        let mut layers = vec![body.into()];
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(popout) = self.ticket_view() {
                layers.push(popout);
            }
            if let Some(tree) = self.history_view() {
                layers.push(tree);
            }
            if let Some(popout) = notices::popout(self) {
                layers.push(popout);
            }
        }
        if self.palette_open {
            layers.push(self.palette_overlay());
        }
        let body: Element<'_, Message, Theme> = if layers.len() == 1 {
            layers.pop().expect("the body")
        } else {
            iced::widget::Stack::with_children(layers)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };

        let window =
            column![self.titlebar(in_titlebar), body, self.status_bar()].height(Length::Fill);
        // A chip at the pointer naming what is being dragged.
        match self.workspace.drag.as_ref().filter(|drag| drag.active) {
            Some(drag) => {
                let chip = container(text(self.drag_label(&drag.source)).size(12))
                    .padding([2, 8])
                    .style(|theme: &Theme| container::Style {
                        background: Some(theme.chrome().into()),
                        border: iced::Border {
                            color: theme.extended().primary.base.color,
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        text_color: Some(theme.extended().background.base.text),
                        ..Default::default()
                    });
                stack![
                    window,
                    iced::widget::pin(chip)
                        .x(drag.cursor.x + 12.0)
                        .y(drag.cursor.y + 8.0)
                ]
                .into()
            }
            None => window.into(),
        }
    }

    /// What a drag chip says: the dragged tab's, group's or pane's title.
    fn drag_label(&self, source: &workspace::DragSource) -> String {
        let snapshot = |key: &RunnerKey| self.workspace.section(key).map(|s| &s.snapshot);
        match source {
            workspace::DragSource::Tab(tab) => snapshot(&tab.runner)
                .and_then(|s| s.tabs().find(|t| t.id == tab.tab))
                .map(|t| t.title.clone()),
            workspace::DragSource::Group(key, group) => snapshot(key)
                .and_then(|s| s.groups().find(|g| g.id == *group))
                .map(|g| g.name.clone()),
            workspace::DragSource::Pane(pane) => self
                .workspace
                .surface_of(pane)
                .map(|surface| self.pane_title(&pane.runner, surface)),
        }
        .unwrap_or_default()
    }

    /// What a pane is called in its grip: its graph's or terminal's title.
    fn pane_title(&self, key: &RunnerKey, surface: Surface) -> String {
        match surface {
            Surface::Graph(graph) => self
                .nodes
                .get(&NodeId(graph))
                .map_or_else(|| "Graph".to_owned(), |node| node.display_name.clone()),
            // A runner never sends a CI surface.
            Surface::Empty | Surface::Ci(_) => "Empty".to_owned(),
            Surface::Terminal(terminal) => {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(label) = self.terminal_label(key, terminal) {
                    return label;
                }
                let _ = key;
                format!("terminal {}", terminal.0)
            }
        }
    }

    /// The tab tree, laid out for where the bar sits -- a row to live in the
    /// titlebar, or a column at the left edge: every runner's tabs and
    /// groups without section headers, each remote one with its host's
    /// glyph, then the Projects section, and the toolbar that opens a
    /// terminal, a graph or a group.
    fn tab_strip(&self) -> Element<'_, Message, Theme> {
        use std::borrow::Cow;
        use workspace::{CollapseKey, Message as W};
        use zeughaus_workspace::WorkspaceItem;

        let placement = self.workspace.placement;
        let left = placement == iced_tabs::Placement::Left;
        // A text field shrinks to nothing in a row that does not fill.
        let name_width = if left {
            Length::Fill
        } else {
            Length::Fixed(120.0)
        };
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut sections: Vec<_> = self
            .workspace
            .sections()
            .iter()
            .map(|section| {
                let key = &section.key;
                #[cfg(not(target_arch = "wasm32"))]
                let host = self.host_of(key);
                #[cfg(target_arch = "wasm32")]
                let host: Option<(char, String)> = None;
                let tab = |t| {
                    let entry = self.tab_entry(key, t);
                    match &host {
                        Some((glyph, name)) => entry.host(*glyph, name.clone()),
                        None => entry,
                    }
                };
                let items = section
                    .snapshot
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        WorkspaceItem::Tab(t) => Some(iced_tabs::Item::Tab(tab(t))),
                        // A project's group is drawn in the Projects section.
                        WorkspaceItem::Group(group) if group.project.is_some() => None,
                        WorkspaceItem::Group(group) => {
                            let editor = self
                                .workspace
                                .renaming_group
                                .as_ref()
                                .filter(|(k, g, _)| k == key && *g == group.id)
                                .map(|(_, _, draft)| {
                                    iced::widget::text_input("Group name", draft)
                                        .id(GROUP_RENAME_INPUT)
                                        .size(12)
                                        .padding([1, 4])
                                        .width(name_width)
                                        .on_input(|text| {
                                            Message::Workspace(W::RenameGroupInput(text))
                                        })
                                        .on_submit(Message::Workspace(W::RenameGroupCommit))
                                        .into()
                                });
                            Some(iced_tabs::Item::Group(iced_tabs::Group {
                                id: group.id,
                                label: Cow::Borrowed(group.name.as_str()),
                                color: workspace::rgba(group.color_rgba),
                                locked: group.locked,
                                collapsed: self
                                    .workspace
                                    .collapsed
                                    .contains(&CollapseKey::Group(key.clone(), group.id)),
                                tabs: group.tabs.iter().map(tab).collect(),
                                editor,
                                host: host.clone().map(|(glyph, name)| (glyph, name.into())),
                                badges: Vec::new(),
                                closable: false,
                            }))
                        }
                    })
                    .collect();
                iced_tabs::Section {
                    id: key.clone(),
                    label: Cow::Borrowed(""),
                    header: false,
                    collapsed: false,
                    controls: Vec::new(),
                    items,
                }
            })
            .collect();
        // What the Projects section's close buttons and badges mean.
        #[cfg(not(target_arch = "wasm32"))]
        let (origins, badges) = {
            let projects = self.projects_section();
            sections.push(projects.section);
            (projects.origins, projects.badges)
        };
        let marker = self
            .workspace
            .drag
            .as_ref()
            .filter(|drag| drag.active)
            .and_then(|drag| drag.marker.clone());
        #[cfg(not(target_arch = "wasm32"))]
        let projects = |key: &RunnerKey| key.as_str() == RunnerKey::PROJECTS;
        let handlers = iced_tabs::Handlers {
            // A view of a project's group is the editor's to close.
            on_close: Box::new(|tab| Message::Workspace(W::CloseTab(tab))),
            on_toggle_section: Box::new(|key| Message::Workspace(W::ToggleSection(key))),
            on_toggle_group: Box::new(|key, group| Message::Workspace(W::ToggleGroup(key, group))),
            #[cfg(not(target_arch = "wasm32"))]
            on_control: Box::new(|_, _| Message::OpenProjectSearch),
            #[cfg(target_arch = "wasm32")]
            on_control: Box::new(|key, _| Message::NewGraph(key)),
            on_press_tab: Box::new(move |tab| {
                #[cfg(not(target_arch = "wasm32"))]
                if projects(&tab.runner) {
                    return Message::ProjectTab(tab.tab);
                }
                Message::Workspace(W::PressTab(tab))
            }),
            on_press_group: Box::new(|key, group| Message::Workspace(W::PressGroup(key, group))),
            on_hover: Box::new(|target| Message::Workspace(W::Hover(target))),
            on_rename_group: Box::new(|key, group| {
                Message::Workspace(W::RenameGroupStart(key, group))
            }),
            on_rename_tab: Box::new(|tab| Message::Workspace(W::RenameTabStart(tab))),
            on_cycle_color: Box::new(|key, group| {
                Message::Workspace(W::CycleGroupColor(key, group))
            }),
            on_dissolve_group: Box::new(|key, group| {
                Message::Workspace(W::DissolveGroup(key, group))
            }),
            // Only a project's group has badges and a close button.
            #[cfg(not(target_arch = "wasm32"))]
            on_group_badge: Box::new(move |key, group, at| {
                badges
                    .get(&group)
                    .and_then(|actions| actions.get(at))
                    .cloned()
                    .unwrap_or(Message::Workspace(W::PressGroup(key, group)))
            }),
            #[cfg(target_arch = "wasm32")]
            on_group_badge: Box::new(|key, group, _| Message::Workspace(W::PressGroup(key, group))),
            #[cfg(not(target_arch = "wasm32"))]
            on_close_group: Box::new(move |key, group| match origins.get(&group) {
                Some(origin) if projects(&key) => Message::DismissProject(origin.clone()),
                _ => Message::Workspace(W::PressGroup(key, group)),
            }),
            #[cfg(target_arch = "wasm32")]
            on_close_group: Box::new(|key, group| Message::Workspace(W::PressGroup(key, group))),
        };
        let renaming = self.workspace.renaming_tab.as_ref().map(|(tab, draft)| {
            let field: Element<'_, Message, Theme> = iced::widget::text_input("Tab name", draft)
                .id(TAB_RENAME_INPUT)
                .size(12)
                .padding([1, 4])
                .width(name_width)
                .on_input(|text| Message::Workspace(W::RenameTabInput(text)))
                .on_submit(Message::Workspace(W::RenameTabCommit))
                .into();
            (tab.clone(), field)
        });
        // A CI view in front is a tab of its project's group; the Overview
        // is none.
        #[cfg(not(target_arch = "wasm32"))]
        let active = match self.shown_project_tab() {
            Some(tab) => Some(tab),
            None if self.page.open => None,
            None => self.workspace.active_tab().cloned(),
        };
        #[cfg(target_arch = "wasm32")]
        let active = self.workspace.active_tab().cloned();
        let tree = iced_tabs::tree(
            sections,
            active,
            placement,
            tab_glyphs(),
            marker,
            renaming,
            handlers,
        );
        // Leaving the bar in the middle of a drag leaves no target in it.
        let tree = mouse_area(tree).on_exit(Message::Workspace(W::LeftBar));

        match placement {
            // A gap keeps the last visible tab off the toolbar when the tabs
            // overflow and scroll.
            iced_tabs::Placement::Top => row![container(tree).width(Length::Fill), self.toolbar()]
                .spacing(12)
                .align_y(iced::Alignment::Center)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            // The same chrome the titlebar has, so a selected tab reads as the
            // content reaching into the bar, as it does on top.
            iced_tabs::Placement::Left => container(
                column![container(self.toolbar()).padding([4, 6]), tree].height(Length::Fill),
            )
            .width(SIDEBAR_WIDTH)
            .height(Length::Fill)
            .style(|theme: &Theme| container::Style {
                background: Some(theme.chrome().into()),
                ..Default::default()
            })
            .into(),
        }
    }

    /// The bar's toolbar: a new shell, graph or group on this machine's
    /// runner, and beside each a choice of another runner.
    fn toolbar(&self) -> Element<'_, Message, Theme> {
        use workspace::Message as W;

        // Every runner whose workspace is attached, this machine's first.
        #[cfg(not(target_arch = "wasm32"))]
        let (local, choices) = {
            let mut choices: Vec<RunnerChoice> = self
                .workspace
                .sections()
                .iter()
                .filter(|section| !section.synthetic() && section.attached)
                .map(|section| {
                    let name = self
                        .runtime
                        .links
                        .get(&section.key)
                        .map_or(section.label.as_str(), |link| link.label.as_str());
                    let text = format!("{} {name}", self.device_glyph_of(&section.key));
                    RunnerChoice {
                        key: section.key.clone(),
                        text,
                    }
                })
                .collect();
            choices.sort_by_key(|choice| Some(&choice.key) != self.local_host.as_ref());
            let local = self
                .local_host
                .clone()
                .filter(|key| self.workspace.attached(key))
                .or_else(|| choices.first().map(|choice| choice.key.clone()));
            (local, choices)
        };
        #[cfg(target_arch = "wasm32")]
        let (local, choices): (Option<RunnerKey>, Vec<RunnerChoice>) = (None, Vec::new());

        let split = |glyph: char,
                     words: &'static str,
                     pressed: Option<Message>,
                     pick: fn(RunnerKey) -> Message|
         -> Element<'_, Message, Theme> {
            let label = text(glyph.to_string())
                .font(crate::fonts::UI)
                .size(HEADER_GLYPH_SIZE)
                .line_height(1.0);
            let mut press = button(label)
                .padding([2, 4])
                .style(|theme: &Theme, status| button::text(theme.base(), status));
            let tip = if pressed.is_some() {
                words
            } else {
                "No runner"
            };
            if let Some(message) = pressed {
                press = press.on_press(message);
            }
            let press = iced::widget::tooltip(
                press,
                container(text(tip).size(12))
                    .padding([3, 6])
                    .style(|theme: &Theme| {
                        let style = iced_tabs::Catalog::tooltip(theme);
                        container::Style {
                            background: style.background,
                            text_color: Some(style.text),
                            border: style.border,
                            ..container::Style::default()
                        }
                    }),
                iced::widget::tooltip::Position::Bottom,
            )
            .gap(4);
            let mut split = row![press].align_y(iced::Alignment::Center);
            if choices.len() >= 2 {
                // The runner a press uses, so the field says where the
                // button opens it.
                let default = choices
                    .iter()
                    .find(|choice| Some(&choice.key) == local.as_ref())
                    .cloned();
                split = split.push(
                    iced::widget::pick_list(choices.clone(), default, move |choice| {
                        pick(choice.key)
                    })
                    .font(crate::fonts::UI)
                    .text_size(12)
                    .padding([2, 4])
                    .handle(iced::widget::pick_list::Handle::Static(
                        iced::widget::pick_list::Icon {
                            font: crate::fonts::UI,
                            code_point: '\u{eab4}',
                            size: Some(10.0.into()),
                            line_height: iced::widget::text::LineHeight::default(),
                            shaping: iced::widget::text::Shaping::Advanced,
                        },
                    ))
                    .style(|theme: &Theme, status| {
                        let text_color = theme.extended().background.base.text;
                        let hovered = !matches!(status, iced::widget::pick_list::Status::Active);
                        iced::widget::pick_list::Style {
                            text_color,
                            placeholder_color: theme.muted(),
                            handle_color: if hovered { text_color } else { theme.muted() },
                            background: if hovered {
                                crate::style::Tokens::of(theme).surface_hover.into()
                            } else {
                                iced::Color::TRANSPARENT.into()
                            },
                            border: iced::Border {
                                radius: 4.0.into(),
                                width: 0.0,
                                color: iced::Color::TRANSPARENT,
                            },
                        }
                    }),
                );
            }
            split.into()
        };
        let graph_target = local.clone().unwrap_or_else(RunnerKey::local);
        let bar = row![
            split(
                GLYPH_SHELL,
                "New shell",
                local
                    .clone()
                    .map(|key| Message::Workspace(W::NewShell(key))),
                |key| Message::Workspace(W::NewShell(key)),
            ),
            split(
                GLYPH_GRAPH,
                "New graph",
                Some(Message::NewGraph(graph_target)),
                Message::NewGraph,
            ),
            split(
                GLYPH_GROUP,
                "New group",
                local
                    .clone()
                    .map(|key| Message::Workspace(W::NewGroup(key))),
                |key| Message::Workspace(W::NewGroup(key)),
            ),
        ]
        .spacing(2)
        .align_y(iced::Alignment::Center);
        // The sidebar is too narrow for three buttons and their choices on
        // one line.
        match self.workspace.placement {
            iced_tabs::Placement::Top => bar.into(),
            iced_tabs::Placement::Left => bar.wrap().vertical_spacing(2.0).into(),
        }
    }

    /// The window's own titlebar, drawn because the system's is turned off:
    /// the corner button that moves the tab bar between the top and the left
    /// edge, the tab strip when it sits on top, and the window buttons.
    /// Everything that is not a control drags the window; a double-click
    /// there maximizes it.
    fn titlebar<'a>(
        &'a self,
        tabs: Option<Element<'a, Message, Theme>>,
    ) -> Element<'a, Message, Theme> {
        // The glyph shows where the tabs go on a press: a sidebar while they
        // sit on top, a top strip while they sit at the left.
        let (glyph, tip) = match self.workspace.placement {
            iced_tabs::Placement::Top => (GLYPH_TABS_LEFT, "Move the tabs to the left"),
            iced_tabs::Placement::Left => (GLYPH_TABS_TOP, "Move the tabs to the top"),
        };
        let toggle = button(placement_glyph(glyph))
            .padding([2, 8])
            .style(|theme: &Theme, status| button::text(theme.base(), status))
            .on_press(Message::Workspace(workspace::Message::TogglePlacement));
        let toggle = titlebar_tip(toggle, tip);
        let mut controls = row![toggle]
            .spacing(4)
            .align_y(iced::Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill);
        controls = match tabs {
            Some(tabs) => controls.push(tabs),
            None => controls.push(space().width(Length::Fill)),
        };
        // The browser's window is the tab it runs in; only native windows
        // have anything to minimize.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let corner = self.window_radius();
            let available = |place: &history::Place| self.place_available(place);
            controls = controls
                .push(nav_button(
                    history::GLYPH_BACK,
                    self.history
                        .can_back(available)
                        .then_some(Message::Nav(crate::message::NavMsg::Back)),
                    "Back",
                ))
                .push(nav_button(
                    history::GLYPH_FORWARD,
                    self.history
                        .can_forward(available)
                        .then_some(Message::Nav(crate::message::NavMsg::Forward)),
                    "Forward",
                ))
                .push(nav_button(
                    history::GLYPH_HISTORY,
                    (self.history.len() > 1)
                        .then_some(Message::Nav(crate::message::NavMsg::ToggleTree)),
                    "History",
                ));
            controls = controls
                .push(window_button(
                    GLYPH_MINIMIZE,
                    Message::WindowMinimize,
                    |theme, status| button::text(theme.base(), status),
                ))
                .push(window_button(
                    if self.window_maximized {
                        GLYPH_RESTORE
                    } else {
                        GLYPH_MAXIMIZE
                    },
                    Message::WindowMaximize,
                    |theme, status| button::text(theme.base(), status),
                ))
                .push(window_button(
                    GLYPH_CLOSE_WINDOW,
                    Message::CloseRequested,
                    move |theme, status| {
                        let style = danger_on_hover(theme.base(), status, button::text);
                        // It sits in the window's corner, flush with both
                        // edges, so its hover is rounded where the window is.
                        button::Style {
                            border: iced::Border {
                                radius: iced::border::top_right(corner),
                                ..style.border
                            },
                            ..style
                        }
                    },
                ));
        }

        // Text and spacers do not capture the mouse, so the drag region
        // behind them stays reachable everywhere but on a control.
        let drag = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(Message::TitlebarPress)
            .on_release(Message::TitlebarRelease)
            .on_move(Message::TitlebarMove)
            .on_exit(Message::TitlebarExit)
            .on_double_click(Message::WindowMaximize);
        container(
            stack![drag, controls]
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .height(TITLEBAR_HEIGHT)
        // Nothing on the right: the close button reaches the window's edge.
        .padding(iced::Padding {
            left: 4.0,
            ..iced::Padding::ZERO
        })
        .style(|theme: &Theme| container::Style {
            background: Some(theme.chrome().into()),
            border: iced::Border {
                radius: iced::border::top(self.window_radius()),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
    }

    /// The tab in front: its split panes, bare. Splitting and closing are
    /// palette commands on the focused pane.
    ///
    /// In the sidebar layout, a tab with more than one pane gives each a
    /// grip to drag it by; while a drag is on, every pane is a drop target
    /// whose side under the pointer lights up.
    fn runner_tab_view(&self) -> Element<'_, Message, Theme> {
        let Some((section, tab)) = self.workspace.active() else {
            return unavailable(
                "No tab",
                "Open a shell or a graph from a section of the tab bar.",
            );
        };
        let key = section.key.clone();
        let grips = tab.pane_count() > 1 && !section.synthetic();
        let drag = self.workspace.drag.as_ref().filter(|drag| drag.active);
        let lit = drag.and_then(|drag| match &drag.target {
            Some(DropTarget::Pane(pane, side)) => Some((pane.pane, *side)),
            _ => None,
        });
        pane_grid::PaneGrid::new(&tab.panes, move |pane, surface, _maximized| {
            let pane_ref = tab.pane_id(pane).map(|pane| PaneRef {
                runner: key.clone(),
                pane,
            });
            let body: Element<'_, Message, Theme> = match surface {
                Surface::Graph(graph) => self.graph_view(NodeId(*graph)),
                // A runner never sends a CI surface.
                Surface::Empty | Surface::Ci(_) => unavailable(
                    "Empty pane",
                    "Its surface could not be restored. Close it or split it again.",
                ),
                Surface::Terminal(terminal) => {
                    self.terminal_pane(pane_ref.clone(), &key, *terminal, false)
                }
            };
            // Always a stack with the body first: iced keeps a child's state
            // by its index, so the overlay coming and going with a drag
            // leaves the terminal selection and the graph's state alone.
            let mut layers = iced::widget::Stack::new().push(body);
            if let (Some(pane_ref), Some(_)) = (&pane_ref, drag) {
                let side = lit.filter(|(p, _)| *p == pane_ref.pane).map(|(_, s)| s);
                layers = layers.push(drop_overlay(pane_ref.clone(), side));
            }
            let body: Element<'_, Message, Theme> = layers.into();
            let content = pane_grid::Content::new(body);
            match pane_ref.filter(|_| grips) {
                Some(pane_ref) => {
                    content.title_bar(pane_grip(self.pane_title(&key, *surface), pane_ref))
                }
                None => content,
            }
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .spacing(2)
        .on_click(|pane| Message::Workspace(workspace::Message::ActivatePane(pane)))
        .on_resize(8, |event| {
            Message::Workspace(workspace::Message::Resize(event))
        })
        .into()
    }

    /// The one line at the bottom of every tab: the graph's size, the
    /// runtime and mux state, and either a hint the user just earned or the
    /// worst error the runtime reports. Workspace-wide, because "reconnecting"
    /// is as true in a terminal tab as in the graph.
    fn status_bar(&self) -> Element<'_, Message, Theme> {
        // Node errors are not computed here -- they arrive with the
        // runtime's published state, like every other value.
        let graph_focused = self.workspace.focused_graph().is_some();
        let error = {
            // A failing node is news in front of its graph; in a terminal or
            // a CI tab it is noise that hides what matters there.
            let node_error = if graph_focused {
                self.node_error_summary()
            } else {
                String::new()
            };
            if node_error.is_empty() {
                self.last_error.clone()
            } else {
                node_error
            }
        };
        // A hint outranks a failing node for the few seconds it lasts: it is
        // the answer to something the user just did, and a graph almost always
        // has something failing in it, which would leave the answer unread.
        let hint = self.hint.as_ref().map(|(text, _)| text.as_str());
        // The size of a graph says nothing about a terminal tab, so the
        // counts are there only while the focused pane shows one.
        let mut segments = Vec::new();
        if let Some(graph) = self.workspace.focused_graph() {
            let in_graph = |id: &NodeId| self.nodes.get(id).is_some_and(|n| n.parent == graph);
            let nodes = self.nodes.values().filter(|n| n.parent == graph).count();
            let edges = self
                .edges
                .iter()
                .filter(|e| in_graph(&e.from_node) && in_graph(&e.to_node))
                .count();
            segments.push(format!(
                "{nodes} {}",
                if nodes == 1 { "node" } else { "nodes" }
            ));
            segments.push(format!(
                "{edges} {}",
                if edges == 1 { "edge" } else { "edges" }
            ));
        }
        segments.extend(self.runtime_segments());
        let mut line = Row::new()
            .spacing(STATUS_GAP)
            .align_y(iced::Alignment::Center);
        for segment in segments {
            line = line.push(text(segment).size(12).color(self.theme.muted()));
        }
        if let Some(hint) = hint {
            line = line.push(
                text(hint)
                    .size(12)
                    .color(self.theme.readable(self.theme.hint())),
            );
        } else if !error.is_empty() {
            line = line.push(status_error(
                &error,
                self.theme.readable(self.theme.error()),
            ));
        }
        // The attention chip at the right end: what needs the user, what
        // works, and the notices.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(chip) = self.page_chip() {
            line = line.push(space().width(Length::Fill)).push(chip);
        }

        container(line)
            .width(Length::Fill)
            .padding([4.0, STATUS_GAP])
            .style(|theme: &Theme| container::Style {
                background: Some(theme.chrome().into()),
                border: iced::Border {
                    radius: iced::border::bottom(self.window_radius()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
    }

    /// A terminal pane in the browser editor: the topology is the same, the
    /// terminal is not there. No PTY, no native transport, and nothing the
    /// user can type into.
    #[cfg(target_arch = "wasm32")]
    fn terminal_pane(
        &self,
        _pane: Option<PaneRef>,
        _key: &RunnerKey,
        _terminal: zeughaus_workspace::TerminalId,
        _read_only: bool,
    ) -> Element<'_, Message, Theme> {
        unavailable(
            "Terminal",
            "Terminals run on the runner and are not shown in the browser editor.",
        )
    }

    fn graph_view(&self, graph: NodeId) -> Element<'_, Message, Theme> {
        // NodeGraph is generic over the id vocabulary declared by `GraphIds`;
        // the renderer stays at its default.
        let mut ng: NodeGraph<'_, GraphIds, Message, Theme> = NodeGraph::new();
        let (position, zoom) = self.camera(graph);

        ng = ng
            .on_connect(|from, to| Message::EdgeConnected { from, to })
            .on_disconnect(|from, to| Message::EdgeDisconnected { from, to })
            .on_move(|delta, node_ids| Message::GroupMoved { node_ids, delta })
            .on_select(Message::SelectionChanged)
            .on_clone(Message::CloneNodes)
            .on_delete(Message::DeleteNodes)
            .on_camera(move |position, zoom| Message::CameraChanged {
                graph: graph.0,
                position,
                zoom,
            })
            .on_resize(|node_id, size| Message::NodeResized { node_id, size })
            .camera(position, zoom)
            .can_connect({
                // With a custom can_connect, iced_nodegraph stops enforcing pin
                // direction itself, so every rule lives here -- and in
                // `wire_refusal`, which is the same rules and the sentence for
                // each of them. What this closure adds is the lookup: the pin
                // declarations, the occupancy the widget reports and the
                // reachability over the real, flat edges.
                let nodes = &self.nodes;
                let edge_index = &self.edge_index;
                let converters = &self.converters;
                move |from, to| {
                    let from_id = NodeId(*from.node_id());
                    let to_id = NodeId(*to.node_id());
                    let pin = |node: NodeId, name: &str| {
                        nodes.get(&node)?.pin_defs.iter().find(|p| &*p.name == name)
                    };
                    let closes_cycle = |from_is_output: bool| {
                        let (source, target) = if from_is_output {
                            (from_id, to_id)
                        } else {
                            (to_id, from_id)
                        };
                        flow_reaches(edge_index, target, source)
                    };
                    wire_refusal(&Wire {
                        same_node: from_id == to_id,
                        from: pin(from_id, from.pin_id().as_str()),
                        to: pin(to_id, to.pin_id().as_str()),
                        from_free: input_not_occupied(from),
                        to_free: input_not_occupied(to),
                        closes_cycle: &closes_cycle,
                        converters,
                    })
                    .is_none()
                }
            })
            .on_connect_refused(|from, to| Message::ConnectRefused { from, to });

        for id in &self.node_order {
            if let Some(node) = self.nodes.get(id) {
                // One graph per pane: a node of another one is not drawn
                // here, and its wires are mapped onto the container that
                // holds it.
                if node.parent != graph {
                    continue;
                }
                let content = build_node_element(
                    &self.theme,
                    node,
                    NodeChrome {
                        display: self.display_values.get(id),
                        settings: self.node_settings.get(id),
                        errors: self.setting_errors.get(id),
                        failure: self.node_error(*id),
                        dim_mask: self.dim_mask(*id, node),
                        size: self.node_sizes.get(id).copied(),
                        is_container: node.is_container,
                        rename: self
                            .renaming
                            .as_ref()
                            .filter(|r| r.node == *id)
                            .map(|r| r.draft.as_str()),
                    },
                );
                // Per-node activity feedback: red marching-ants on error. There
                // is no "working" state to draw -- this process does not
                // execute, so a node is never mid-run here.
                let errored = self.node_error(*id).is_some();
                let node_widget = ng_node(node.id.0, node.position, content)
                    // The editor's selection is the one that counts: it is
                    // what a restart restores and what delete and clone act on.
                    .selected(self.selected.contains(id))
                    .resizable(is_display(&node.type_id))
                    .style(move |theme: &Theme, status| {
                        let base = default_node_style(theme.base(), status);
                        if errored {
                            return NodeStyle {
                                corner_radius: 8.0,
                                opacity: 0.88,
                                border_color: theme.error().into(),
                                border_pattern: Pattern::dashed(2.0, 6.0, 4.0).flow(25.0),
                                ..base
                            };
                        }
                        match status {
                            NodeStatus::Selected => NodeStyle {
                                corner_radius: 8.0,
                                opacity: 0.88,
                                border_color: theme.accent().into(),
                                border_pattern: Pattern::solid(2.5),
                                ..base
                            },
                            NodeStatus::Idle => NodeStyle {
                                corner_radius: 8.0,
                                opacity: 0.88,
                                ..base
                            },
                        }
                    })
                    .pin_style(
                        |theme: &Theme, pin: &PinInfo<'_, GraphIds>, _other, status| PinStyle {
                            color: pin.info().color.into(),
                            shape: pin.info().shape,
                            ..default_pin_style(theme.base(), status)
                        },
                    );
                ng = ng.push_node(node_widget);
            }
        }

        for edge in &self.edges {
            // Both ends mapped into this graph first: an edge into a subgraph is
            // drawn on the container's pin, and one that touches neither this
            // graph nor its containers is not drawn at all.
            let (Some((from_node, from_pin)), Some((to_node, to_pin))) = (
                self.view_endpoint(graph, edge.from_node, &edge.from_pin, true),
                self.view_endpoint(graph, edge.to_node, &edge.to_pin, false),
            ) else {
                continue;
            };

            // Edge color follows the source pin's type, dimmed while that output
            // carries nothing: an edge is only as live as the value on it.
            let edge_color = self
                .nodes
                .get(&from_node)
                .and_then(|n| n.pin_defs.iter().find(|p| &*p.name == from_pin.as_str()))
                .map(|p| pin_color(&self.theme, &p.ty))
                .unwrap_or_else(|| self.theme.muted());
            // Read on the real source pin, not the mapped one: a container has
            // no outputs of its own, so the value lives on the boundary node.
            let edge_color = if self
                .output_value(edge.from_node, edge.from_pin.as_str())
                .is_some()
            {
                edge_color
            } else {
                dim(edge_color)
            };

            // An edge reflects its source node's state: red marching-ants when
            // the source errored (broken data).
            let src_error = self.node_error(edge.from_node).is_some();

            // Transmission mode is decided by the target pin: a Trigger input
            // carries Events (animated flowing dash), a Sample input carries
            // State (calm solid line).
            let is_event = self
                .nodes
                .get(&to_node)
                .and_then(|n| n.pin_defs.iter().find(|p| &*p.name == to_pin.as_str()))
                .map(|p| p.pin_kind == PinKind::Trigger)
                .unwrap_or(false);

            let edge_widget = ng_edge(
                edge.id,
                PinRef::new(from_node.0, from_pin),
                PinRef::new(to_node.0, to_pin),
            )
            .style(move |theme: &Theme, status, _start, _end| {
                if src_error {
                    return EdgeStyle::error(theme.base(), status);
                }
                let base = default_edge_style(theme.base(), status);
                EdgeStyle {
                    stroke_color: edge_color.into(),
                    // Event edges flow; state edges stay solid.
                    pattern: if is_event {
                        Pattern::dashed(2.0, 7.0, 5.0).flow(20.0)
                    } else {
                        base.pattern
                    },
                    ..base
                }
            });
            // One dot per value the runtime delivered across this edge. Keyed
            // by edge id, so a wire that carries an unchanged value still shows
            // the traffic on it -- which the colour alone cannot.
            #[cfg(not(target_arch = "wasm32"))]
            let edge_widget = {
                let born = self.runtime.particles.get(&edge.id).into_iter().flatten();
                edge_widget.particles(born.map(move |born| {
                    particle(*born, PARTICLE_SPEED).style(move |theme: &Theme| ParticleStyle {
                        color: edge_color,
                        ..default_particle_style(theme.base())
                    })
                }))
            };
            ng = ng.push_edge(edge_widget);
        }

        // The hint layer is always there, empty once the graph has a node:
        // the canvas keeps its place in the widget tree either way, so its
        // state survives the first node. Text only, so every pointer event
        // reaches the canvas below.
        let mut hint = Column::new().spacing(4.0).align_x(iced::Alignment::Center);
        if !self.nodes.values().any(|node| node.parent == graph) {
            let shortcut = if cfg!(target_os = "macos") {
                "Ctrl+Space or Cmd+Shift+P adds a node"
            } else {
                "Ctrl+Space adds a node"
            };
            hint = hint
                .push(text("Empty graph").size(14).color(self.theme.muted()))
                .push(text(shortcut).size(12).color(self.theme.muted()));
        }
        stack![
            container(ng).width(Length::Fill).height(Length::Fill),
            container(hint).center(Length::Fill),
        ]
        .into()
    }

    /// The command palette over whatever the window shows: it acts on the
    /// whole editor (tabs, panes, terminals, the graph), so it belongs to no
    /// single surface.
    fn palette_overlay(&self) -> Element<'_, Message, Theme> {
        palette::view(
            &self.palette_input,
            &self.theme,
            &self.palette_commands,
            self.palette_selected,
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen_with(|event, status, id| {
            // Only the CI letters ask whether a widget took the key.
            #[cfg(target_arch = "wasm32")]
            let _ = status;
            match event {
                Event::Window(iced::window::Event::Opened { size, .. }) => {
                    return Some(Message::WindowOpened { id, size });
                }
                Event::Window(iced::window::Event::Resized(size)) => {
                    return Some(Message::WindowResized { size });
                }
                Event::Window(iced::window::Event::Rescaled(scale_factor)) => {
                    return Some(Message::WindowRescaled(scale_factor));
                }
                // The mouse's thumb buttons walk the history, wherever the
                // pointer is: no widget uses them.
                #[cfg(not(target_arch = "wasm32"))]
                Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Back)) => {
                    return Some(Message::Nav(crate::message::NavMsg::Back));
                }
                #[cfg(not(target_arch = "wasm32"))]
                Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Forward)) => {
                    return Some(Message::Nav(crate::message::NavMsg::Forward));
                }
                #[cfg(not(target_arch = "wasm32"))]
                Event::Window(iced::window::Event::Focused) => {
                    return Some(Message::WindowFocused(true));
                }
                #[cfg(not(target_arch = "wasm32"))]
                Event::Window(iced::window::Event::Unfocused) => {
                    return Some(Message::WindowFocused(false));
                }
                _ => {}
            }
            if let Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event {
                if is_palette_shortcut(&key, modifiers) {
                    return Some(Message::TogglePalette);
                }
                if let Some(step) = tab_step(&key, modifiers) {
                    return Some(Message::CycleTab(step));
                }
                // Letters no widget took (a text field or a terminal would
                // have): the CI list in front acts on its cursor. Cancel
                // asks for Shift, since it stops work.
                #[cfg(not(target_arch = "wasm32"))]
                if status == iced::event::Status::Ignored {
                    use crate::message::CiShortcut;
                    let shortcut = match (&key, modifiers) {
                        (keyboard::Key::Character(c), m) if m.is_empty() => match c.as_str() {
                            "r" => Some(CiShortcut::Rerun),
                            "l" => Some(CiShortcut::OpenLog),
                            "h" => Some(CiShortcut::Left),
                            "j" => Some(CiShortcut::Next),
                            "k" => Some(CiShortcut::Previous),
                            "a" => Some(CiShortcut::Approve),
                            "p" => Some(CiShortcut::Plan),
                            _ => None,
                        },
                        (keyboard::Key::Character(c), keyboard::Modifiers::SHIFT)
                            if c.eq_ignore_ascii_case("c") =>
                        {
                            Some(CiShortcut::Cancel)
                        }
                        (keyboard::Key::Named(keyboard::key::Named::ArrowLeft), m)
                            if m.is_empty() =>
                        {
                            Some(CiShortcut::Left)
                        }
                        (keyboard::Key::Named(keyboard::key::Named::ArrowRight), m)
                            if m.is_empty() =>
                        {
                            Some(CiShortcut::Right)
                        }
                        _ => None,
                    };
                    if let Some(shortcut) = shortcut {
                        return Some(Message::CiShortcut(shortcut));
                    }
                }

                // Ctrl+S = Save, Ctrl+O = Load
                if (modifiers.control() || modifiers.command())
                    && let keyboard::Key::Character(ref c) = key
                {
                    match c.as_str() {
                        "s" => return Some(Message::SaveGraph),
                        "o" => return Some(Message::LoadGraph),
                        _ => {}
                    }
                }

                match key {
                    keyboard::Key::Named(keyboard::key::Named::Escape) => {
                        return Some(Message::Escape);
                    }
                    keyboard::Key::Named(keyboard::key::Named::Enter) => {
                        return Some(Message::PaletteConfirm);
                    }
                    keyboard::Key::Named(keyboard::key::Named::ArrowUp) if modifiers.is_empty() => {
                        return Some(Message::KeyStep(-1));
                    }
                    keyboard::Key::Named(keyboard::key::Named::ArrowDown)
                        if modifiers.is_empty() =>
                    {
                        return Some(Message::KeyStep(1));
                    }
                    _ => {}
                }
            }
            None
        });

        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut subs = vec![events];
        subs.push(iced::window::close_requests().map(|_| Message::CloseRequested));

        // Always subscribed, in a window and headless alike: without the
        // handler, SIGUSR1's default action ends the process.
        #[cfg(unix)]
        subs.push(Subscription::run(crate::restart::sigusr1).map(|()| Message::Reinstalled));
        #[cfg(not(target_arch = "wasm32"))]
        subs.push(crate::update::subscription(
            self.ci_urls.first().cloned(),
            self.channel.clone(),
        ));

        // The library only auto-redraws for animated edges, not node borders.
        // While any node is in error, drive ~30fps redraws so its marching-ants
        // border animates. Native only: iced::time::every needs the tokio
        // executor feature.
        #[cfg(not(target_arch = "wasm32"))]
        if self.board_animating() {
            subs.push(iced::window::frames().map(|_| Message::Tick));
        }
        // What runs or waits on the page pulses.
        #[cfg(not(target_arch = "wasm32"))]
        if self.page_pulsing() {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(50)).map(|_| Message::Tick),
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self.failing_nodes().is_empty() {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(33)).map(|_| Message::Tick),
            );
        }

        // A hint ages out on its own, so it needs a clock of its own: the
        // error tick only runs while a node is failing.
        #[cfg(not(target_arch = "wasm32"))]
        if self.hint.is_some() {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(250)).map(|_| Message::Tick),
            );
        }

        // The notices age, and the transient ones expire, on a clock of
        // their own.
        #[cfg(not(target_arch = "wasm32"))]
        if !self.notices.is_empty() {
            subs.push(
                iced::time::every(std::time::Duration::from_secs(1)).map(|_| Message::NoticeTick),
            );
        }

        // The runner list and the settings edits that have gone quiet are
        // looked at on a steady cadence: fine-grained only while an edit
        // waits out its debounce, once a second otherwise, so an idle
        // editor does not wake ten times a second to find nothing.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let period = if self.pending.is_empty() {
                std::time::Duration::from_secs(1)
            } else {
                std::time::Duration::from_millis(100)
            };
            subs.push(iced::time::every(period).map(|_| Message::SyncPoll));
        }

        // The CI views ask their runners again on a slow clock; a change
        // reaches them as an event at once.
        #[cfg(not(target_arch = "wasm32"))]
        if !self.ci.is_empty() {
            subs.push(
                iced::time::every(std::time::Duration::from_secs(5)).map(|_| Message::CiPoll),
            );
        }

        // Running pipelines and jobs show their elapsed seconds, which only
        // a redraw moves; the clock exists while such a channel is in front.
        #[cfg(not(target_arch = "wasm32"))]
        if self.ci_clock_wanted() {
            subs.push(iced::time::every(std::time::Duration::from_secs(1)).map(|_| Message::Tick));
        }

        // A split drag holds its newest ratio back; without a clock the last
        // one of a gesture would never be sent, and the runner would keep a
        // ratio from the middle of the drag.
        #[cfg(not(target_arch = "wasm32"))]
        if self.workspace.resize_pending() {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(100))
                    .map(|_| Message::Workspace(workspace::Message::FlushResize)),
            );
        }

        // The release of a press on a tab, a group header or a pane grip is
        // followed wherever it happens, over widgets that capture it too.
        // Always listened for: a fast click delivers the press and its
        // release in one batch, before the press has made any subscription
        // that depends on it. Without a press the release changes nothing.
        subs.push(iced::event::listen_with(
            |event, _status, _id| match event {
                Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
                | Event::Touch(iced::touch::Event::FingerLifted { .. }) => {
                    Some(Message::Workspace(workspace::Message::DragReleased))
                }
                Event::Touch(iced::touch::Event::FingerLost { .. }) => {
                    Some(Message::Workspace(workspace::Message::DragCancelled))
                }
                _ => None,
            },
        ));
        // The pointer is followed only while a press is held.
        if self.workspace.drag.is_some() {
            subs.push(iced::event::listen_with(
                |event, _status, _id| match event {
                    Event::Mouse(iced::mouse::Event::CursorMoved { position })
                    | Event::Touch(iced::touch::Event::FingerMoved { position, .. }) => {
                        Some(Message::Workspace(workspace::Message::DragMoved(position)))
                    }
                    Event::Keyboard(keyboard::Event::KeyPressed {
                        key: keyboard::Key::Named(keyboard::key::Named::Escape),
                        ..
                    }) => Some(Message::Workspace(workspace::Message::DragCancelled)),
                    _ => None,
                },
            ));
        }

        Subscription::batch(subs)
    }

    /// What every surface draws with. Cloned per frame, which is one atomic
    /// bump: the theme itself is shared.
    pub fn theme(&self) -> Theme {
        self.theme.clone()
    }
}

/// Ctrl+Space everywhere; on macOS also Cmd+Shift+P, because Ctrl+Space
/// switches the input source there by default.
pub(crate) fn is_palette_shortcut(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> bool {
    is_toggle_shortcut(key, modifiers)
        || (cfg!(target_os = "macos")
            && modifiers.logo()
            && modifiers.shift()
            && !modifiers.control()
            && matches!(key, keyboard::Key::Character(c) if c.eq_ignore_ascii_case("p")))
}

/// Ctrl+PageDown and Ctrl+PageUp: the next and the previous tab, as in a
/// browser.
fn tab_step(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Option<isize> {
    if !modifiers.control() || modifiers.shift() || modifiers.alt() || modifiers.logo() {
        return None;
    }
    match key {
        keyboard::Key::Named(keyboard::key::Named::PageDown) => Some(1),
        keyboard::Key::Named(keyboard::key::Named::PageUp) => Some(-1),
        _ => None,
    }
}

/// The keys that belong to the window even while a terminal has the
/// keyboard: they never reach the child.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_app_shortcut(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> bool {
    is_palette_shortcut(key, modifiers) || tab_step(key, modifiers).is_some()
}

/// A pane with nothing to draw: what it should hold, and why it does not.
/// Centred and plain, so an unreachable surface reads as a state and not as
/// a broken layout.
fn unavailable<'a>(what: &'a str, why: &'a str) -> Element<'a, Message, Theme> {
    container(column![text(what).size(18), text(why).size(12)].spacing(6))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::Alignment::Center)
        .align_y(iced::Alignment::Center)
        .into()
}

/// Toolbar glyphs from the bundled Nerd Font: codicons for terminal, type
/// hierarchy (a node graph) and new folder (a group).
const GLYPH_SHELL: char = '\u{ea85}';
const GLYPH_GRAPH: char = '\u{ebb9}';
const GLYPH_GROUP: char = '\u{ea80}';
/// What a header glyph is drawn at: about 14 px wide in the Propo face.
const HEADER_GLYPH_SIZE: f32 = 16.0;

/// The tab tree's own glyphs: codicons (chevrons, close) of the editor's
/// face. A locked group says nothing extra: it has no colour dot and no
/// close button to begin with.
fn tab_glyphs() -> iced_tabs::Glyphs {
    iced_tabs::Glyphs {
        font: Some(crate::fonts::UI),
        expanded: '\u{eab4}',
        collapsed: '\u{eab6}',
        close: '\u{ea76}',
        locked: None,
        control_size: HEADER_GLYPH_SIZE,
    }
}

/// A runner the toolbar's choices offer, named as the bar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunnerChoice {
    key: RunnerKey,
    text: String,
}

impl std::fmt::Display for RunnerChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl App {
    /// One tab of a section as the tab tree shows it, with the status of
    /// an agent in one of its terminals.
    fn tab_entry<'a>(
        &'a self,
        key: &RunnerKey,
        tab: &'a zeughaus_workspace::TabSnapshot,
    ) -> iced_tabs::Tab<'a, TabRef> {
        let mut entry = iced_tabs::Tab::new(
            TabRef {
                runner: key.clone(),
                tab: tab.id,
            },
            tab.title.as_str(),
        );
        if let Some(accent) = workspace::accent(tab) {
            entry = entry.accent(accent);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(agent) = self
            .runtime
            .agents()
            .filter(|(runner, _)| *runner == key)
            .find(|(_, e)| tab.root.terminals().any(|t| t.0 == e.terminal))
            .and_then(|(_, e)| e.agent.as_ref())
        {
            entry = entry.badge(
                agents::role_glyph(agent.role),
                agents::agent_color(agent.state, &self.theme),
            );
        }
        entry
    }
}

/// The strip above a pane of a split tab: its title, and a grip that starts
/// dragging the pane.
fn pane_grip<'a>(title: String, pane: PaneRef) -> pane_grid::TitleBar<'a, Message, Theme> {
    let grip = mouse_area(text("\u{283F}").size(12))
        .on_press(Message::Workspace(workspace::Message::PressPane(pane)))
        .interaction(iced::mouse::Interaction::Grab);
    let strip = row![grip, text(title).size(11)]
        .spacing(6)
        .align_y(iced::Alignment::Center);
    pane_grid::TitleBar::new(
        container(strip)
            .height(PANE_GRIP_HEIGHT)
            .padding([0, 6])
            .align_y(iced::Alignment::Center),
    )
    .style(|theme: &Theme| container::Style {
        background: Some(theme.chrome().into()),
        text_color: Some(theme.muted()),
        ..Default::default()
    })
}

/// The status bar's error: the codicon error glyph before the words.
fn status_error(error: &str, color: iced::Color) -> Element<'static, Message, Theme> {
    row![
        text('\u{ea87}'.to_string())
            .size(12)
            .line_height(iced::widget::text::LineHeight::Absolute(12.0.into()))
            .color(color),
        text(error.to_owned()).size(12).color(color),
    ]
    .spacing(4)
    .align_y(iced::Alignment::Center)
    .into()
}

/// What covers a pane while something is dragged: it reports which side of
/// the pane the pointer is near, and lights that half up.
fn drop_overlay<'a>(
    pane: PaneRef,
    side: Option<zeughaus_workspace::Side>,
) -> Element<'a, Message, Theme> {
    use zeughaus_workspace::Side;
    iced::widget::responsive(move |size| {
        let lit: Element<'a, Message, Theme> = match side {
            None => space().into(),
            Some(side) => {
                let (width, height) = match side {
                    Side::Left | Side::Right => (Length::FillPortion(1), Length::Fill),
                    Side::Top | Side::Bottom => (Length::Fill, Length::FillPortion(1)),
                };
                let block =
                    container(space())
                        .width(width)
                        .height(height)
                        .style(|theme: &Theme| container::Style {
                            background: Some(
                                theme.extended().primary.base.color.scale_alpha(0.35).into(),
                            ),
                            ..Default::default()
                        });
                // Half of the pane: the lit block beside an empty one.
                match side {
                    Side::Left => row![block, space().width(Length::FillPortion(1))].into(),
                    Side::Right => row![space().width(Length::FillPortion(1)), block].into(),
                    Side::Top => column![block, space().height(Length::FillPortion(1))].into(),
                    Side::Bottom => column![space().height(Length::FillPortion(1)), block].into(),
                }
            }
        };
        let hover = pane.clone();
        mouse_area(container(lit).width(Length::Fill).height(Length::Fill))
            .on_move(move |at| {
                Message::Workspace(workspace::Message::HoverPane(
                    hover.clone(),
                    workspace::side_at(at, size),
                ))
            })
            .on_exit(Message::Workspace(workspace::Message::LeftPane(
                pane.clone(),
            )))
            .into()
    })
    .into()
}

/// Codicons of the window's own controls, about 10 px wide.
#[cfg(not(target_arch = "wasm32"))]
const GLYPH_MINIMIZE: char = '\u{eaba}';
#[cfg(not(target_arch = "wasm32"))]
const GLYPH_MAXIMIZE: char = '\u{eab9}';
#[cfg(not(target_arch = "wasm32"))]
const GLYPH_RESTORE: char = '\u{eabb}';
#[cfg(not(target_arch = "wasm32"))]
const GLYPH_CLOSE_WINDOW: char = '\u{eab8}';
const WINDOW_GLYPH_SIZE: f32 = 12.0;
/// The placement toggle: a sidebar, or a strip along the top.
const GLYPH_TABS_LEFT: char = '\u{ebf3}';
const GLYPH_TABS_TOP: char = '\u{ebf6}';

/// The placement toggle's glyph.
fn placement_glyph(glyph: char) -> Element<'static, Message, Theme> {
    text(glyph.to_string())
        .size(WINDOW_GLYPH_SIZE)
        .line_height(1.0)
        .into()
}

/// A titlebar button: minimize, maximize, close. Flat, so the bar reads as
/// one strip and not as a row of boxes; as tall as the bar, so a hover fills
/// it from edge to edge.
#[cfg(not(target_arch = "wasm32"))]
fn window_button(
    glyph: char,
    message: Message,
    style: impl Fn(&Theme, button::Status) -> button::Style + 'static,
) -> Element<'static, Message, Theme> {
    button(
        text(glyph.to_string())
            .size(WINDOW_GLYPH_SIZE)
            .center()
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(TITLEBAR_HEIGHT)
    .height(Length::Fill)
    .padding(0)
    .style(style)
    .on_press(message)
    .into()
}

/// A titlebar button of the history: shaped as the window's buttons, with a
/// tooltip below; without a message it is disabled and dims.
#[cfg(not(target_arch = "wasm32"))]
fn nav_button(
    glyph: char,
    message: Option<Message>,
    tip: &'static str,
) -> Element<'static, Message, Theme> {
    let button = button(
        text(glyph.to_string())
            .size(WINDOW_GLYPH_SIZE)
            .center()
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(TITLEBAR_HEIGHT)
    .height(Length::Fill)
    .padding(0)
    .style(|theme: &Theme, status| button::text(theme.base(), status))
    .on_press_maybe(message);
    titlebar_tip(button, tip)
}

/// `content` with `words` in a bubble below it, styled as the tab bar's
/// tooltips are.
fn titlebar_tip<'a>(
    content: impl Into<Element<'a, Message, Theme>>,
    words: &'a str,
) -> Element<'a, Message, Theme> {
    iced::widget::tooltip(
        content,
        container(text(words).size(12))
            .padding([3, 6])
            .style(|theme: &Theme| {
                let style = iced_tabs::Catalog::tooltip(theme);
                container::Style {
                    background: style.background,
                    text_color: Some(style.text),
                    border: style.border,
                    ..container::Style::default()
                }
            }),
        iced::widget::tooltip::Position::Bottom,
    )
    .gap(4)
    .into()
}

/// The style of a button that closes or deletes something: `rest` until the
/// pointer is on it, iced's danger style while hovered or pressed. Red at rest
/// would shout from every node and every titlebar.
fn danger_on_hover(
    theme: &iced::Theme,
    status: button::Status,
    rest: fn(&iced::Theme, button::Status) -> button::Style,
) -> button::Style {
    match status {
        button::Status::Hovered | button::Status::Pressed => button::danger(theme, status),
        button::Status::Active | button::Status::Disabled => rest(theme, status),
    }
}

/// Invisible hit zones along the window edges and corners that start a
/// native resize drag. An undecorated window has no system resize borders,
/// so the editor draws its own on top of the whole view.
#[cfg(not(target_arch = "wasm32"))]
fn resize_frame() -> Element<'static, Message, Theme> {
    use iced::mouse::Interaction;
    use iced::window::Direction;

    /// Thickness of the edge strips.
    const EDGE: f32 = 5.0;
    /// Reach of the corner grips along each edge.
    const CORNER: f32 = 16.0;

    fn grip(
        width: impl Into<Length>,
        height: impl Into<Length>,
        direction: Direction,
        cursor: Interaction,
    ) -> Element<'static, Message, Theme> {
        mouse_area(space().width(width).height(height))
            .on_press(Message::WindowResize(direction))
            .interaction(cursor)
            .into()
    }

    column![
        row![
            grip(
                CORNER,
                EDGE,
                Direction::NorthWest,
                Interaction::ResizingDiagonallyDown
            ),
            grip(
                Length::Fill,
                EDGE,
                Direction::North,
                Interaction::ResizingVertically
            ),
            grip(
                CORNER,
                EDGE,
                Direction::NorthEast,
                Interaction::ResizingDiagonallyUp
            ),
        ]
        .width(Length::Fill),
        row![
            column![
                grip(
                    EDGE,
                    CORNER,
                    Direction::NorthWest,
                    Interaction::ResizingDiagonallyDown
                ),
                grip(
                    EDGE,
                    Length::Fill,
                    Direction::West,
                    Interaction::ResizingHorizontally
                ),
                grip(
                    EDGE,
                    CORNER,
                    Direction::SouthWest,
                    Interaction::ResizingDiagonallyUp
                ),
            ]
            .height(Length::Fill),
            space().width(Length::Fill),
            column![
                grip(
                    EDGE,
                    CORNER,
                    Direction::NorthEast,
                    Interaction::ResizingDiagonallyUp
                ),
                grip(
                    EDGE,
                    Length::Fill,
                    Direction::East,
                    Interaction::ResizingHorizontally
                ),
                grip(
                    EDGE,
                    CORNER,
                    Direction::SouthEast,
                    Interaction::ResizingDiagonallyDown
                ),
            ]
            .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill),
        row![
            grip(
                CORNER,
                EDGE,
                Direction::SouthWest,
                Interaction::ResizingDiagonallyUp
            ),
            grip(
                Length::Fill,
                EDGE,
                Direction::South,
                Interaction::ResizingVertically
            ),
            grip(
                CORNER,
                EDGE,
                Direction::SouthEast,
                Interaction::ResizingDiagonallyDown
            ),
        ]
        .width(Length::Fill),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

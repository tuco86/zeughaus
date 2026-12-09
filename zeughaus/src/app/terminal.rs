//! The hosts' workspaces and terminals as this editor holds them: one
//! workspace attachment per host link, one kraxn view per terminal on
//! screen, and the panes that draw them.
//!
//! Native only: a terminal is a PTY on a host reached over QUIC, and the
//! browser editor has neither.

use std::collections::{BTreeMap, HashMap};

use iced::widget::container;
use iced::{Element, Task};
use kraxn::TerminalInfo;
use kraxn_weida::Access;
use zeughaus_theme::Theme;

use super::ci::JobRef;
use super::{App, unavailable};
use crate::message::Message;
use crate::mux::{self, MuxEvent};
use crate::term::{self, Done, LiveTerminal, Said, Source, ViewEvent};
use crate::workspace::{PaneRef, RunnerKey, Surface};

/// The terminal's font size in logical pixels: 12 pt at 96 dpi, what a
/// desktop terminal defaults to. One size for every pane: the cell grid is
/// measured from it, and two panes at different sizes would report
/// different geometries for the same terminal.
const TERMINAL_FONT_SIZE: f32 = 16.0;

/// Logical pixels between a terminal's grid and the pane's left and right
/// edges, so the first and last column do not touch the pane border.
const TERMINAL_PADDING: f32 = 8.0;
/// Logical pixels above and below the grid, in the terminal's background,
/// so the first row does not sit on the tab bar's edge.
const TERMINAL_PADDING_Y: f32 = 4.0;

/// Which view a terminal widget shows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum TermRef {
    /// Terminal `n` of a host link's user.
    Host(RunnerKey, zeughaus_workspace::TerminalId),
    /// The transcript of a CI's job: the CI link's key and the job.
    Job(RunnerKey, JobRef),
}

/// Everything this editor holds about one host's workspace attachment.
///
/// Replaced wholesale when the host link's route changes. The control
/// task's handle aborts on drop, so dropping this is also how the
/// attachment is given up.
pub(super) struct MuxState {
    /// Which attachment the events on screen came from, drawn from the
    /// editor-wide epoch counter: a message the replaced task queued names
    /// no live attachment.
    epoch: u64,
    /// Sends topology commands, once the control task has started far
    /// enough to hand one out.
    commands: Option<crate::mux::CommandSender>,
    /// Whether the last thing the control task said was an attach. Drives
    /// the status bar and decides whether a structural command may be sent.
    pub attached: bool,
    workspace: Option<zeughaus_workspace::WorkspaceSnapshot>,
    /// Commands sent and not yet answered, by their correlation id. Resent
    /// with the same id after a reattach, which the daemon deduplicates, so a
    /// split made while the network blinked happens once rather than twice or
    /// not at all.
    pending: HashMap<zeughaus_workspace::RequestId, zeughaus_workspace::TopologyCommand>,
    next_request: u64,
    _control: iced::task::Handle,
}

impl App {
    /// Whether the user is looking at `terminal` of host link `key`: the
    /// window has the keyboard, no CI page covers the workspace, and the
    /// focused pane shows it.
    pub(super) fn watched(
        &self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
    ) -> bool {
        self.window_focused
            && !self.page.open
            && self.workspace.focused_pane().is_some_and(|pane| {
                pane.runner == *key
                    && self.workspace.surface_of(pane) == Some(Surface::Terminal(terminal))
            })
    }

    /// Replaces `key`'s workspace attachment with one on its current route.
    pub(super) fn restart_mux(&mut self, key: &RunnerKey) -> Task<Message> {
        self.mux.remove(key);
        let Some(route) = self
            .runtime
            .links
            .get(key)
            .and_then(|link| link.route())
            .cloned()
        else {
            // Nothing serves a shell: the section keeps no tabs.
            self.workspace.detach(key);
            self.rebuild_palette();
            return Task::none();
        };
        self.runtime.next_epoch += 1;
        let epoch = self.runtime.next_epoch;
        let (task, handle) =
            Task::run(mux::control(route), move |event| Message::Mux(epoch, event)).abortable();
        self.mux.insert(
            key.clone(),
            MuxState {
                epoch,
                commands: None,
                attached: false,
                workspace: None,
                pending: HashMap::new(),
                next_request: 0,
                _control: handle.abort_on_drop(),
            },
        );
        // What the palette offers about a host depends on there being one.
        self.rebuild_palette();
        task
    }

    /// The host whose attachment `epoch` names, if it is still live.
    fn mux_key(&self, epoch: u64) -> Option<RunnerKey> {
        self.mux
            .iter()
            .find(|(_, mux)| mux.epoch == epoch)
            .map(|(key, _)| key.clone())
    }

    /// What a control task said.
    pub(super) fn apply_mux(&mut self, epoch: u64, event: MuxEvent) -> Task<Message> {
        let Some(key) = self.mux_key(epoch) else {
            return Task::none();
        };
        match event {
            MuxEvent::Ready(sender) => {
                if let Some(mux) = self.mux.get_mut(&key) {
                    mux.commands = Some(sender);
                }
                Task::none()
            }
            MuxEvent::Attached(workspace) => {
                let Some(mux) = self.mux.get_mut(&key) else {
                    return Task::none();
                };
                mux.attached = true;
                mux.workspace = Some((*workspace).clone());
                // Sent before the blink and unanswered: the daemon
                // deduplicates by request id, so this applies at most once.
                let resend: Vec<zeughaus_workspace::message::Command> = mux
                    .pending
                    .iter()
                    .map(|(request, command)| zeughaus_workspace::message::Command {
                        request: *request,
                        command: command.clone(),
                    })
                    .collect();
                if let Some(sender) = mux.commands.as_mut() {
                    for command in resend {
                        let _ = sender.try_send(command);
                    }
                }
                self.workspace.apply_snapshot(&key, *workspace);
                self.rebuild_palette();
                self.reconcile_terminals(&key)
            }
            MuxEvent::Workspace(snapshot) => {
                let Some(mux) = self.mux.get_mut(&key) else {
                    return Task::none();
                };
                mux.workspace = Some((*snapshot).clone());
                self.workspace.apply_snapshot(&key, *snapshot);
                self.rebuild_palette();
                self.reconcile_terminals(&key)
            }
            MuxEvent::Reply(reply) => {
                let Some(mux) = self.mux.get_mut(&key) else {
                    return Task::none();
                };
                mux.pending.remove(&reply.request);
                if let zeughaus_workspace::CommandOutcome::Refused { reason } = reply.outcome {
                    self.hint = Some((reason, iced::time::Instant::now()));
                    // What this window waited for is not coming; a stale
                    // wait would pull a later, unrelated tab to the front.
                    self.pending_graph_focus = None;
                    self.workspace.forget_expected(&key);
                }
                Task::none()
            }
            // The workspace stays on display as last-known; the terminals'
            // views have streams of their own.
            MuxEvent::Lost => {
                if let Some(mux) = self.mux.get_mut(&key) {
                    mux.attached = false;
                }
                Task::none()
            }
        }
    }

    /// Brings `key`'s terminal views in line with what its workspace and the
    /// page show.
    ///
    /// One view per terminal a tab references or the page docks: a pane's
    /// with control, a docked one's only looking. Nothing for a terminal
    /// that was closed, and no second view for one already followed with
    /// the access it needs.
    pub(super) fn reconcile_terminals(&mut self, key: &RunnerKey) -> Task<Message> {
        let Some(route) = self
            .runtime
            .links
            .get(key)
            .and_then(|link| link.route())
            .cloned()
        else {
            return Task::none();
        };
        let mut wanted: BTreeMap<zeughaus_workspace::TerminalId, Access> = self
            .page_terminals(key)
            .into_iter()
            .map(|terminal| (terminal, Access::View))
            .collect();
        if let Some(workspace) = self.mux.get(key).and_then(|mux| mux.workspace.as_ref()) {
            for terminal in workspace.terminals() {
                wanted.insert(terminal, Access::Control);
            }
        }
        // Removal is the whole lifetime: the handle aborts on drop, so a
        // closed pane's stream cannot outlive it.
        self.terms.retain(|term, live| match term {
            TermRef::Host(host, terminal) if host == key => {
                wanted.get(terminal) == Some(&live.access())
            }
            _ => true,
        });
        let mut tasks = Vec::new();
        for (terminal, access) in wanted {
            let term = TermRef::Host(key.clone(), terminal);
            if self.terms.contains_key(&term) {
                continue;
            }
            let source = Source::Host {
                route: route.clone(),
                terminal: terminal.0,
            };
            tasks.push(self.start_view(term, source, access, false));
        }
        Task::batch(tasks)
    }

    /// Starts following `source` as view `term`.
    pub(super) fn start_view(
        &mut self,
        term: TermRef,
        source: Source,
        access: Access,
        finished: bool,
    ) -> Task<Message> {
        self.runtime.next_epoch += 1;
        let epoch = self.runtime.next_epoch;
        let tag = term.clone();
        let (task, handle) = Task::run(term::follow(source, access), move |event| {
            Message::TermView(tag.clone(), epoch, event)
        })
        .abortable();
        self.terms
            .insert(term, LiveTerminal::new(epoch, access, finished, handle));
        task
    }

    /// What one view's task said.
    pub(super) fn apply_term_view(
        &mut self,
        term: TermRef,
        epoch: u64,
        event: ViewEvent,
    ) -> Task<Message> {
        let (theme, scale) = (&self.theme, self.scale_factor);
        let Some(live) = self.terms.get_mut(&term).filter(|live| live.epoch == epoch) else {
            return Task::none();
        };
        let said = match event {
            ViewEvent::Joined(up) => {
                live.joined(up);
                return Task::none();
            }
            ViewEvent::Down(down) => match live.down(*down, || first_info(theme, scale)) {
                Ok(said) => said,
                Err(e) => {
                    eprintln!("[term] {term:?}: {e}");
                    None
                }
            },
            ViewEvent::Ended(why) => {
                self.terms.remove(&term);
                return match term {
                    TermRef::Job(ci, job) => self.transcript_ended(&ci, &job, why),
                    TermRef::Host(..) => Task::none(),
                };
            }
        };
        // A transcript says what a job said when it ran, which is not news,
        // and nothing of a job reaches this machine's clipboard.
        let (Some(said), TermRef::Host(key, terminal)) = (said, term) else {
            return Task::none();
        };
        match said {
            Said::Clipboard(sequence) => {
                if self.watched(&key, terminal) {
                    clipboard_write(&sequence)
                } else {
                    Task::none()
                }
            }
            Said::Notification { title, body } => {
                self.terminal_notice(&key, terminal, title, body);
                Task::none()
            }
            Said::Show(json) => self.terminal_show(&key, terminal, &json),
        }
    }

    /// A notification a terminal asked for, as a notice. An agent's own
    /// "waiting for input" says what its status already does as a notice of
    /// its own, and a terminal the user looks at already shows whatever the
    /// child wanted to say.
    fn terminal_notice(
        &mut self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
        title: String,
        body: String,
    ) {
        let entry = self
            .runtime
            .activity
            .get(key)
            .and_then(|entries| entries.iter().find(|e| e.terminal == terminal.0));
        let agent = entry.is_some_and(|e| e.agent.is_some());
        if agent || self.watched(key, terminal) {
            return;
        }
        let summary = Some(title)
            .filter(|title| !title.is_empty())
            .or_else(|| entry.map(|e| e.label.clone()).filter(|l| !l.is_empty()))
            .unwrap_or_else(|| "Zeughaus".to_owned());
        self.raise(
            None,
            crate::notices::Severity::Info,
            summary,
            body,
            false,
            Some(crate::message::NoticeTarget::Terminal(
                key.clone(),
                terminal,
            )),
        );
    }

    /// A ticket a terminal's program asked to show. Only the editor whose
    /// user picked the link opens it: the one holding the lease, or for a
    /// view that cannot hold it the one looking at it.
    fn terminal_show(
        &mut self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
        json: &str,
    ) -> Task<Message> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let Some(ticket) = zeughaus_link::ShowTicket::parse(json, now_ms) else {
            return Task::none();
        };
        let Some(live) = self.terms.get(&TermRef::Host(key.clone(), terminal)) else {
            return Task::none();
        };
        let ours =
            live.controlling() || (live.access() == Access::View && self.watched(key, terminal));
        if ours {
            self.show_ticket(&ticket.repo, ticket.number)
        } else {
            Task::none()
        }
    }

    /// What a terminal pane reported the user did.
    pub(super) fn apply_terminal_action(
        &mut self,
        pane: PaneRef,
        action: iced_kraxn::Action,
    ) -> Task<Message> {
        let Some(Surface::Terminal(terminal)) = self.workspace.surface_of(&pane) else {
            return Task::none();
        };
        let term = TermRef::Host(pane.runner.clone(), terminal);
        self.terminal_action(term, action, Some(pane))
    }

    /// What a view the page shows reported the user did: a docked terminal
    /// or a transcript, looked at, not driven.
    pub(super) fn apply_page_terminal_action(
        &mut self,
        term: TermRef,
        action: iced_kraxn::Action,
    ) -> Task<Message> {
        self.terminal_action(term, action, None)
    }

    /// One view's action; without a pane it is read-only.
    fn terminal_action(
        &mut self,
        term: TermRef,
        action: iced_kraxn::Action,
        pane: Option<PaneRef>,
    ) -> Task<Message> {
        let theme = &self.theme;
        let Some(live) = self.terms.get_mut(&term) else {
            return Task::none();
        };
        let info = |width, height| theme.terminal_info(width, height);
        let done = match live.act(action, pane.is_none(), info) {
            Ok(done) => done,
            Err(e) => {
                eprintln!("[term] {term:?}: {e}");
                None
            }
        };
        match done {
            None => Task::none(),
            Some(Done::Copy(text)) => iced::clipboard::write(text),
            Some(Done::OpenLink(url)) => {
                // Only a Ctrl+click on the link gets here.
                if let Err(e) = open_link(&url) {
                    eprintln!("[term] link {url}: {e}");
                    self.hint = Some((format!("{url}: {e}"), iced::time::Instant::now()));
                }
                Task::none()
            }
            Some(Done::Focused(focused)) => {
                if focused && let Some(pane) = pane {
                    self.workspace.focus(pane);
                }
                Task::none()
            }
        }
    }

    /// Sends a structural change to `key`'s host, or says why it cannot.
    pub(super) fn send_topology(
        &mut self,
        key: &RunnerKey,
        command: zeughaus_workspace::TopologyCommand,
    ) {
        let refusal = match self.mux.get_mut(key) {
            None if key.is_synthetic() => Some("no host executes these graphs"),
            None => Some("no workspace on this host: it cannot be changed"),
            Some(mux) if !mux.attached => Some("reconnecting: the change was not sent"),
            Some(mux) => {
                mux.next_request += 1;
                let request = zeughaus_workspace::RequestId(mux.next_request);
                let wire = zeughaus_workspace::message::Command {
                    request,
                    command: command.clone(),
                };
                match mux.commands.as_mut().map(|sender| sender.try_send(wire)) {
                    Some(Ok(())) => {
                        mux.pending.insert(request, command);
                        None
                    }
                    Some(Err(_)) | None => Some("the host is not taking commands"),
                }
            }
        };
        if let Some(refusal) = refusal {
            self.hint = Some((refusal.to_owned(), iced::time::Instant::now()));
        }
    }

    /// What a terminal is called where it has no tab title: the label its
    /// host reports for it.
    pub(super) fn terminal_label(
        &self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
    ) -> Option<String> {
        self.runtime
            .activity
            .get(key)?
            .iter()
            .find(|e| e.terminal == terminal.0)
            .map(|e| e.label.clone())
            .filter(|label| !label.is_empty())
    }

    /// Terminals this window has scrolled back, with how many rows above the
    /// live screen their view is: what a restart hands on.
    #[cfg(unix)]
    pub(super) fn terminal_scrolls(&self) -> Vec<(RunnerKey, zeughaus_workspace::TerminalId, i64)> {
        self.terms
            .iter()
            .filter_map(|(term, live)| match term {
                TermRef::Host(key, terminal) if live.scrolled() > 0 => {
                    Some((key.clone(), *terminal, live.scrolled()))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether `terminal`'s first screen has arrived, so it can scroll.
    pub(super) fn terminal_has_screen(
        &self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
    ) -> bool {
        self.terms
            .get(&TermRef::Host(key.clone(), terminal))
            .is_some_and(|live| live.screen().is_some())
    }

    /// Scrolls `terminal`'s view `rows` up from its live screen.
    pub(super) fn scroll_terminal(
        &mut self,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
        rows: i64,
    ) {
        if let Some(live) = self.terms.get_mut(&TermRef::Host(key.clone(), terminal))
            && let Err(e) = live.scroll_back(rows)
        {
            eprintln!("[term] {terminal}: {e}");
        }
    }

    /// One terminal pane.
    ///
    /// The terminal itself: one widget drawing the view, with the keyboard
    /// when its pane is focused and the session's lease when this view holds
    /// it. A viewer sees the same screen and gets the take-control shortcut
    /// instead of the keys. A `read_only` pane is never the controlling
    /// one: a docked terminal is looked at, not driven.
    pub(super) fn terminal_pane(
        &self,
        pane: Option<PaneRef>,
        key: &RunnerKey,
        terminal: zeughaus_workspace::TerminalId,
        read_only: bool,
    ) -> Element<'_, Message, Theme> {
        // The palette or a name field takes the keyboard while it is open; a
        // shell that kept it would receive everything typed there.
        let focused = !self.palette_open
            && self.workspace.renaming_group.is_none()
            && self.workspace.renaming_tab.is_none()
            && pane.is_some()
            && pane.as_ref() == self.workspace.focused_pane();
        let term = TermRef::Host(key.clone(), terminal);
        let on_action: Box<dyn Fn(iced_kraxn::Action) -> Message> = match pane {
            Some(pane) if !read_only => {
                Box::new(move |action| Message::TerminalAction(pane.clone(), action))
            }
            _ => {
                let term = term.clone();
                Box::new(move |action| Message::PageTerminal(term.clone(), action))
            }
        };
        self.terminal_widget(&term, read_only, focused, on_action)
    }

    /// A view the page shows: a docked terminal or a transcript, read-only.
    pub(super) fn page_terminal(&self, term: &TermRef) -> Element<'_, Message, Theme> {
        let tag = term.clone();
        let on_action: Box<dyn Fn(iced_kraxn::Action) -> Message> =
            Box::new(move |action| Message::PageTerminal(tag.clone(), action));
        self.terminal_widget(term, true, false, on_action)
    }

    fn terminal_widget<'a>(
        &'a self,
        term: &TermRef,
        read_only: bool,
        focused: bool,
        on_action: Box<dyn Fn(iced_kraxn::Action) -> Message>,
    ) -> Element<'a, Message, Theme> {
        let Some((live, screen)) = self
            .terms
            .get(term)
            .and_then(|live| Some((live, live.screen()?)))
        else {
            return unavailable("Terminal", "Waiting for the session's first screen.");
        };
        let widget = screen
            .view()
            .font(crate::fonts::TERMINAL)
            .font_size(TERMINAL_FONT_SIZE)
            .padding(TERMINAL_PADDING)
            .scale_factor(self.scale_factor)
            .focused(focused)
            .controlling(!read_only && live.controlling())
            // A finished log has no session to size; it follows its pane.
            .sizing(live.finished())
            .reserved(super::is_app_shortcut)
            .on_action(on_action);
        let background = self.theme.scheme().background;
        container(widget)
            .padding([TERMINAL_PADDING_Y, 0.0])
            .style(move |_: &Theme| container::Style {
                background: Some(background.into()),
                ..container::Style::default()
            })
            .into()
    }
}

/// What a view first tells its session, before its pane was measured: the
/// cell of the terminal face at the window's scale, in `theme`'s colours.
fn first_info(theme: &Theme, scale: f32) -> TerminalInfo {
    let cell = iced_kraxn::cell_size(crate::fonts::TERMINAL, TERMINAL_FONT_SIZE);
    let side = |length: f32| (length * scale).round().clamp(1.0, f32::from(u16::MAX)) as u16;
    theme.terminal_info(side(cell.width), side(cell.height))
}

/// Puts what an OSC 52 write holds where it names: the clipboard (also when
/// it names neither), the primary selection, or both.
fn clipboard_write(sequence: &[u8]) -> Task<Message> {
    let Some(data) = kraxn::clipboard_contents(sequence) else {
        return Task::none();
    };
    let text = String::from_utf8_lossy(&data).into_owned();
    let targets = kraxn::clipboard_targets(sequence);
    let primary = targets.iter().any(|t| matches!(t, b'p' | b's'));
    let mut tasks = Vec::new();
    if targets.contains(&b'c') || !primary {
        tasks.push(iced::clipboard::write(text.clone()));
    }
    if primary {
        tasks.push(iced::clipboard::write_primary(text));
    }
    Task::batch(tasks)
}

/// Opens a link the user activated with the platform's handler. Only schemes
/// that name something to show: a link from a terminal or a document must
/// not become an arbitrary launcher invocation.
pub(super) fn open_link(url: &str) -> Result<(), String> {
    let scheme = url.split_once(':').map(|(scheme, _)| scheme);
    match scheme.map(str::to_ascii_lowercase).as_deref() {
        Some("http" | "https" | "file") => open::that_detached(url).map_err(|e| e.to_string()),
        _ => Err("only http, https and file links are opened".to_owned()),
    }
}

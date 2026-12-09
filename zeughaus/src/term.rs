//! Terminals as kraxn sessions, viewed in this editor.
//!
//! Terminal `n` of a user on a host is session `n` of its shim, which this
//! editor joins through a route to `Service::Session(n)` of that user. A CI
//! job's transcript is a session of the CI's own kraxn server; while the job
//! runs, the CI also names the terminal on its host, which a view joins when
//! the CI's copy cannot be replayed for this editor's engine.
//!
//! One task per view ([`follow`]): it joins, hands over the sender for what
//! goes up the stream, and forwards what comes down. A view that fell behind
//! (`Down::Lagged`) joins again for a restore, and so does a host terminal's
//! view whose stream ended, after a pause that doubles from 250 ms to 4 s;
//! a CI copy whose stream ended was withdrawn, and the app asks the CI what
//! became of it.
//!
//! [`LiveTerminal`] is what the app holds of a view: the `iced_kraxn`
//! terminal fed with what the session sends, and what the widget's actions
//! send back.

pub mod uservar;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::futures::{FutureExt, SinkExt, Stream};
use iced_kraxn::{Action, History, Terminal};
use kraxn::{Input, KeyKind, LogId, Target, TerminalInfo, clipboard_reply};
use kraxn_weida::{Access, Dial, Down, Refusal, Up, VIEW_PATH, View};
use tokio::sync::mpsc::UnboundedSender;
use zeughaus_link::SHOW_VAR;
use zeughaus_link::route::Service;

use crate::transport::{Endpoint, HostRoute, QUIC, client_tls, first_dial, policy};

/// The history rows a restore carries; the rest come in pages as the view
/// scrolls back.
pub const HISTORY_ROWS: u64 = 1_000;

/// How long a stream has to last to count as a working one: below it a
/// session that ends every stream at once is joined again after a growing
/// pause rather than in a loop.
const STABLE_UPTIME: Duration = Duration::from_secs(5);

/// The most live output one message to the window carries.
const MAX_MERGED_LIVE: usize = 1 << 20;

/// Where a view's session is.
#[derive(Debug, Clone)]
pub enum Source {
    /// Terminal `terminal` of a host link's user.
    Host { route: HostRoute, terminal: u64 },
    /// Session `session` of a CI's kraxn server; while the job runs, its
    /// terminal on its host as well.
    Ci {
        endpoint: Endpoint,
        session: String,
        live: Option<(HostRoute, u64)>,
    },
}

impl Source {
    /// The name the session goes by in log lines.
    fn label(&self) -> String {
        match self {
            Source::Host { route, terminal } => format!("{route:?} terminal {terminal}"),
            Source::Ci { session, .. } => format!("transcript {session}"),
        }
    }
}

/// What a view task reports.
#[derive(Debug, Clone)]
pub enum ViewEvent {
    /// A stream joined: frames up go here. Its restore follows.
    Joined(UnboundedSender<Up>),
    /// A frame of the session. Boxed: the catalog's `Session` kind makes a
    /// `Down` larger than every other message the window handles.
    Down(Box<Down>),
    /// A CI's copy ended its stream, and the task with it: `None` when it
    /// was withdrawn, or why it cannot be viewed.
    Ended(Option<String>),
}

/// How one stream ended.
enum StreamEnd {
    /// Nobody takes what the view says any more.
    Unwanted,
    /// The view fell behind, or the stream ended.
    Rejoin,
    /// The session's copy cannot be replayed here, `engine` recorded it.
    OtherEngine(u32),
    /// The stream ended without a refusal.
    Ended,
}

/// Follows one session for as long as the editor wants it, joining it with
/// at most `access`.
pub fn follow(source: Source, access: Access) -> impl Stream<Item = ViewEvent> {
    // One message waits at a time: the window draws once per message, at
    // the display's pace, so output that arrives meanwhile has to wait in
    // the view and go out merged (`stream`), not queue up a frame per read.
    iced::stream::channel(1, async move |mut out| {
        let Some(runtime) = QUIC.as_ref() else {
            eprintln!("[term] no QUIC runtime");
            return;
        };
        let label = source.label();
        // Whether a CI's copy turned out to be of another engine: its
        // terminal on its host is joined from then on.
        let mut on_host = false;
        let mut attempt = 0u32;
        loop {
            if attempt > 0 {
                tokio::time::sleep(policy().delay(attempt)).await;
            }
            let started = Instant::now();
            let end = match join(runtime, &source, on_host, access).await {
                Ok(view) => stream(view, &mut out).await,
                Err(e) => {
                    if attempt == 0 {
                        eprintln!("[term] {label}: {e}");
                    }
                    StreamEnd::Rejoin
                }
            };
            match end {
                StreamEnd::Unwanted => return,
                StreamEnd::Rejoin => {}
                StreamEnd::OtherEngine(engine) => match &source {
                    Source::Ci { live: Some(_), .. } if !on_host => {
                        on_host = true;
                        attempt = 0;
                        continue;
                    }
                    _ => {
                        let why = format!(
                            "kept by an engine this editor does not replay (version {engine})"
                        );
                        let _ = out.send(ViewEvent::Ended(Some(why))).await;
                        return;
                    }
                },
                StreamEnd::Ended => {
                    if matches!(source, Source::Ci { .. }) {
                        let _ = out.send(ViewEvent::Ended(None)).await;
                        return;
                    }
                }
            }
            attempt = if started.elapsed() >= STABLE_UPTIME {
                1
            } else {
                attempt.saturating_add(1)
            };
        }
    })
}

/// Joins the session `source` names: a CI's copy, or with `on_host` the
/// terminal the copy is of.
async fn join(
    runtime: &weida::Runtime,
    source: &Source,
    on_host: bool,
    access: Access,
) -> Result<View, String> {
    let (dial, session): (Box<dyn Dial>, String) = match source {
        Source::Host { route, terminal } => (
            Box::new(route.dial(Service::Session(*terminal), VIEW_PATH).await?),
            terminal.to_string(),
        ),
        Source::Ci {
            live: Some((route, terminal)),
            ..
        } if on_host => (
            Box::new(route.dial(Service::Session(*terminal), VIEW_PATH).await?),
            terminal.to_string(),
        ),
        Source::Ci {
            endpoint, session, ..
        } => {
            let url = endpoint.path(VIEW_PATH)?;
            let requester = runtime.requester(client_tls());
            first_dial(&url, || requester.connect(&url)).await?;
            (Box::new(requester), session.clone())
        }
    };
    View::join(
        runtime,
        &*dial,
        &session,
        Target::NATIVE,
        HISTORY_ROWS,
        None,
        access,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Forwards one stream's frames until it ends. Live output that is already
/// there when a frame goes out goes with it, up to [`MAX_MERGED_LIVE`].
async fn stream(mut view: View, out: &mut mpsc::Sender<ViewEvent>) -> StreamEnd {
    if out.send(ViewEvent::Joined(view.sender())).await.is_err() {
        return StreamEnd::Unwanted;
    }
    let mut held = None;
    let mut ended = false;
    loop {
        let down = match held.take() {
            Some(down) => down,
            None if ended => return StreamEnd::Ended,
            None => match view.next().await {
                Some(down) => down,
                None => return StreamEnd::Ended,
            },
        };
        let down = match down {
            Down::Lagged => return StreamEnd::Rejoin,
            Down::Refused(Refusal::OtherEngine { engine }) => {
                return StreamEnd::OtherEngine(engine);
            }
            Down::Refused(refusal) => {
                eprintln!("[term] the session refused: {refusal:?}");
                return StreamEnd::Ended;
            }
            Down::Live {
                mut bytes,
                mut rows,
            } => {
                while bytes.len() < MAX_MERGED_LIVE {
                    match view.next().now_or_never() {
                        Some(Some(Down::Live {
                            bytes: more,
                            rows: after,
                        })) => {
                            bytes.extend_from_slice(&more);
                            rows = after;
                        }
                        Some(Some(other)) => {
                            held = Some(other);
                            break;
                        }
                        Some(None) => {
                            ended = true;
                            break;
                        }
                        None => break,
                    }
                }
                Down::Live { bytes, rows }
            }
            down => down,
        };
        if out.send(ViewEvent::Down(Box::new(down))).await.is_err() {
            return StreamEnd::Unwanted;
        }
    }
}

/// Rows asked of the session, and those that arrived.
pub struct Remote {
    up: UnboundedSender<Up>,
    next: u64,
    asked: HashMap<u64, Range<u64>>,
    waiting: HashSet<(u64, u64)>,
    arrived: HashMap<(u64, u64), Vec<u8>>,
}

impl History for Remote {
    fn rows(&mut self, range: Range<u64>, _: &Target) -> kraxn::Result<Option<Vec<u8>>> {
        let key = (range.start, range.end);
        if let Some(bytes) = self.arrived.remove(&key) {
            return Ok(Some(bytes));
        }
        if self.waiting.insert(key) {
            self.next += 1;
            self.asked.insert(self.next, range.clone());
            let _ = self.up.send(Up::Rows {
                id: self.next,
                range,
            });
        }
        Ok(None)
    }
}

impl Remote {
    fn new(up: UnboundedSender<Up>) -> Remote {
        Remote {
            up,
            next: 0,
            asked: HashMap::new(),
            waiting: HashSet::new(),
            arrived: HashMap::new(),
        }
    }

    fn arrived(&mut self, id: u64, bytes: Vec<u8>) {
        if let Some(range) = self.asked.remove(&id) {
            let key = (range.start, range.end);
            self.waiting.remove(&key);
            self.arrived.insert(key, bytes);
        }
    }

    /// A new stream: what was asked on the old one is not coming, and is
    /// asked again there when the view still wants it.
    fn rejoined(&mut self, up: UnboundedSender<Up>) {
        self.up = up;
        self.asked.clear();
        self.waiting.clear();
    }
}

/// What a session said that the app acts on.
#[derive(Debug, Clone)]
pub enum Said {
    /// A program wrote the clipboard: the OSC 52 sequence.
    Clipboard(Vec<u8>),
    /// A program asked for a desktop notification.
    Notification { title: String, body: String },
    /// A program asked the editor to show a ticket: the variable's JSON.
    Show(String),
}

/// What the user did in a view that the app carries out.
#[derive(Debug, Clone)]
pub enum Done {
    Copy(String),
    OpenLink(String),
    /// A press landed in the pane while it did not have the keyboard.
    Focused(bool),
}

/// One view of a session as the app holds it.
pub struct LiveTerminal {
    /// Which task feeds it: a frame a replaced one queued is not applied.
    pub epoch: u64,
    access: Access,
    /// The screen, once the first restore arrived.
    terminal: Option<Terminal<Remote>>,
    /// The log the screen is of: a restore of another one starts over.
    log: Option<LogId>,
    /// The log's history rows: ED 3 erased those before the start.
    rows: Range<u64>,
    /// Frames up the stream, while one is joined.
    up: Option<UnboundedSender<Up>>,
    /// Whether this view holds the session's lease.
    controlling: bool,
    /// A log that ended: shown by its history alone.
    finished: bool,
    /// Lines the view is scrolled up from the live screen, as the user
    /// scrolled them.
    scrolled: i64,
    shows: uservar::Scanner,
    /// Aborts on drop: the entry is the view's whole lifetime.
    _task: iced::task::Handle,
}

impl LiveTerminal {
    /// A view joined with `access`; with `finished`, of a log that ended.
    pub fn new(epoch: u64, access: Access, finished: bool, task: iced::task::Handle) -> Self {
        LiveTerminal {
            epoch,
            access,
            terminal: None,
            log: None,
            rows: 0..0,
            up: None,
            controlling: false,
            finished,
            scrolled: 0,
            shows: uservar::Scanner::new(SHOW_VAR),
            _task: task.abort_on_drop(),
        }
    }

    /// The screen, once the first restore arrived.
    pub fn screen(&self) -> Option<&Terminal<Remote>> {
        self.terminal.as_ref()
    }

    pub fn access(&self) -> Access {
        self.access
    }

    pub fn controlling(&self) -> bool {
        self.controlling
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Lines scrolled up from the live screen, which a restart hands on.
    #[cfg(unix)]
    pub fn scrolled(&self) -> i64 {
        self.scrolled
    }

    fn send(&self, up: Up) {
        if let Some(sender) = &self.up {
            let _ = sender.send(up);
        }
    }

    /// A stream joined; frames up go to `up` from now on.
    pub fn joined(&mut self, up: UnboundedSender<Up>) {
        if let Some(terminal) = &mut self.terminal {
            terminal.history().rejoined(up.clone());
        }
        self.up = Some(up);
        // The lease was the old stream's; the new one says its own.
        self.controlling = false;
    }

    /// Applies a frame of the session. `info` is what the session is told
    /// about this editor's terminal, asked for when a screen is made.
    pub fn down(
        &mut self,
        down: Down,
        info: impl FnOnce() -> TerminalInfo,
    ) -> kraxn::Result<Option<Said>> {
        match down {
            Down::Restore {
                bytes,
                dims,
                rows,
                log,
                ..
            } => {
                // A restore only comes after the join that handed over the
                // sender.
                let Some(up) = self.up.clone() else {
                    return Ok(None);
                };
                let same_log = self.log == Some(log);
                match self.terminal.as_mut().filter(|_| same_log) {
                    Some(terminal) => {
                        terminal.restore(&bytes, dims);
                        terminal.set_history_start(rows.start);
                        if self.finished {
                            terminal.refresh(rows.end)?;
                        }
                    }
                    None if self.finished => {
                        self.terminal = Some(Terminal::finished(
                            Remote::new(up),
                            rows.clone(),
                            dims,
                            Target::NATIVE,
                            info(),
                        )?);
                    }
                    None => {
                        let mut terminal =
                            Terminal::new(&bytes, dims, Remote::new(up), Target::NATIVE, info());
                        terminal.set_history_start(rows.start);
                        self.terminal = Some(terminal);
                    }
                }
                self.log = Some(log);
                self.rows = rows;
                self.scrolled = 0;
            }
            Down::Live { bytes, rows } => {
                let show = self.shows.scan(&bytes).pop();
                if let Some(terminal) = &mut self.terminal {
                    terminal.set_history_start(rows.start);
                    terminal.feed(&bytes, rows.end)?;
                }
                self.rows = rows;
                return Ok(show.map(Said::Show));
            }
            Down::Resize(dims) => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.resize(dims, self.rows.end)?;
                }
            }
            Down::Rows { id, bytes, .. } => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.history().arrived(id, bytes);
                    terminal.refresh(self.rows.end)?;
                }
            }
            Down::Control(controlling) => self.controlling = controlling,
            // Nothing of the clipboard leaves this machine: a program that
            // reads it reads an empty one.
            Down::ClipboardRead(query) => {
                self.send(Up::ClipboardReply(clipboard_reply(&query, b"")))
            }
            Down::ClipboardWrite(sequence) => return Ok(Some(Said::Clipboard(sequence))),
            Down::Notification { title, body } => {
                return Ok(Some(Said::Notification { title, body }));
            }
            _ => {}
        }
        Ok(None)
    }

    /// Carries out what the user did in the widget; `read_only` views send
    /// no input, take no lease and leave the size to whoever drives the
    /// session. `info` is what the session is told about a terminal whose
    /// cell is the given size in device pixels.
    pub fn act(
        &mut self,
        action: Action,
        read_only: bool,
        info: impl FnOnce(u16, u16) -> TerminalInfo,
    ) -> kraxn::Result<Option<Done>> {
        match action {
            Action::Input(_) | Action::TakeControl | Action::ReleaseControl if read_only => {}
            Action::Input(input) => {
                let typed = match &input {
                    Input::Key(key) => key.kind != KeyKind::Release,
                    Input::Paste(_) => true,
                    _ => false,
                };
                if typed && let Some(terminal) = &mut self.terminal {
                    terminal.follow();
                    self.scrolled = 0;
                }
                self.send(Up::Input(input));
            }
            Action::Scroll(lines) => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.scroll(lines, self.rows.end)?;
                    self.scrolled = self.scrolled.saturating_add(lines).max(0);
                }
            }
            // A finished log has no session to size: it is laid out for the
            // pane it is shown in.
            Action::Resize(dims, asked) if self.finished => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.set_info(info(asked.cell_width, asked.cell_height));
                    terminal.resize(dims, self.rows.end)?;
                }
            }
            Action::Resize(..) if read_only => {}
            Action::Resize(dims, asked) => {
                let info = info(asked.cell_width, asked.cell_height);
                if let Some(terminal) = &mut self.terminal {
                    terminal.set_info(info.clone());
                }
                self.send(Up::Size(dims, info));
            }
            Action::Copy(text) => return Ok(Some(Done::Copy(text))),
            Action::OpenLink(url) => return Ok(Some(Done::OpenLink(url))),
            Action::Focused(focused) => return Ok(Some(Done::Focused(focused))),
            Action::TakeControl => self.send(Up::TakeControl),
            Action::ReleaseControl => self.send(Up::ReleaseControl),
        }
        Ok(None)
    }

    /// Scrolls `lines` up from the live screen: a restarted editor's view
    /// back where the one before it was.
    pub fn scroll_back(&mut self, lines: i64) -> kraxn::Result<()> {
        if let Some(terminal) = &mut self.terminal {
            terminal.scroll(lines, self.rows.end)?;
            self.scrolled = self.scrolled.saturating_add(lines).max(0);
        }
        Ok(())
    }
}

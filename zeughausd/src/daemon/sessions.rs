//! A user's terminals on this host: the registry of what the daemon started
//! for the user, its activity, the local API the user's worker and shims
//! call, and the workspace that shows the terminals.
//!
//! A terminal is a shim (`zeughausd shim`) that runs the child on a PTY and
//! records it. The daemon keeps what the shim is to run (in memory, until
//! the shim has it: the request holds an environment and the values the log
//! masks), where the workspace shows the terminal, and what the shim's
//! catalog says of it: the title, the status of an omp agent in it, and how
//! its child ended. A terminal is forgotten once its shim is gone, or when
//! its shim has not parked within 30 s of the terminal's start or the
//! daemon's: a shim that never ran, or one that ended while no daemon
//! watched.
//!
//! The paths, all on `Service::Daemon`:
//!
//! - `/workspace`: the user's workspace ([`control`]).
//! - `/activity`: every terminal, then each change of one.
//! - `/daemon/spawn`, `/daemon/wait`, `/daemon/close`, `/daemon/runner`,
//!   `/daemon/shim-spec` and `/daemon/graphs`: the local API
//!   (`zeughaus_link::daemon`), which the router lets the user's own
//!   processes alone reach.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use kraxn_weida::{CATALOG_PATH, Catalog, Dial, Down, SessionInfo};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, oneshot, watch};
use zeughaus_link::activity::{ActivityUpdate, write_update};
use zeughaus_link::agents::checkout_of;
use zeughaus_link::daemon::{
    self, CloseRequest, DAEMON_CLOSE_PATH, DAEMON_GRAPHS_PATH, DAEMON_RUNNER_PATH,
    DAEMON_SHIM_SPEC_PATH, DAEMON_SPAWN_PATH, DAEMON_WAIT_PATH, DAEMON_WATCH_PATH, EXIT_ANNOTATION,
    GraphSync, Placement, RunExit, RunnerName, SecretDocs, ShimSpec, ShimSpecRequest, SizePolicy,
    SpawnReply, SpawnRequest, WaitRequest,
};
use zeughaus_link::route::{Access, Address, Caller, Forward, Refusal, Service};
use zeughaus_link::{
    ACTIVITY_PATH, AGENT_VAR, ActivityEntry, ActivityKind, ActivityState, AgentStatus,
};
use zeughaus_mux::workspace::ProfileId;
use zeughaus_mux::{
    CommandOutcome, RunnerIncarnation, TerminalId, TopologyCommand, WorkspaceSnapshot,
};
use zeughaus_route::{Duplex, PARK_WAIT};

use super::close;
use super::spawn;
use super::users::User;
use super::workspace::control::{self, Clients, Control};
use super::workspace::persist::{self, SavedTerminal, SavedWorkspace};
use super::workspace::{WORKSPACE_PATH, Workspace};
use super::{Key, Shared};
use crate::shim::CLOSE_PATH;

/// How often the reaper looks at the terminals.
const REAP_EVERY: Duration = Duration::from_millis(250);

/// Every this many sweeps (2 s) the reaper also looks for agents whose
/// process is gone.
const AGENT_CHECK_SWEEPS: u64 = 8;

/// How long a terminal's shim has to park, after the terminal's start or
/// the daemon's.
const PARK_DEADLINE: Duration = Duration::from_secs(30);

/// Closed terminals the activity lists and `/daemon/wait` still answers
/// for.
const CLOSED_KEPT: usize = 256;

/// Changes an `/activity` reader may fall behind by before it gets the
/// whole list again.
const ACTIVITY_BACKLOG: usize = 256;

/// How long a catalog that could not be opened waits before the next try.
const CATALOG_RETRY: Duration = Duration::from_secs(1);

/// What the shell of a pane is called until its child sets a title.
const SHELL_LABEL: &str = "Shell";

/// The size a terminal of a pane starts with, until its viewers size it.
const PANE_COLS: u16 = 80;
const PANE_ROWS: u16 = 24;

/// The file a user's workspace is kept in, in the user's directory.
const WORKSPACE_FILE: &str = "workspace.json";

/// How a terminal ended whose shim is gone without saying.
const KILLED: RunExit = RunExit {
    code: None,
    killed: true,
};

/// What a terminal's shim runs, and the id of the log it records.
type Spec = (SpawnRequest, [u8; 16]);

/// One user's terminals and workspace.
pub struct UserHost {
    shared: Arc<Shared>,
    user: User,
    /// `<state-dir>/users/<name>`.
    dir: PathBuf,
    /// The state directory of the user's worker.
    worker_state: PathBuf,
    incarnation: RunnerIncarnation,
    state: Mutex<State>,
    clients: Clients,
    /// The generation of the newest saved state written.
    written: Mutex<u64>,
}

impl UserHost {
    /// The user's terminals and workspace as `<dir>/workspace.json` left
    /// them; its terminals wait for their shims to park.
    pub fn new(
        shared: Arc<Shared>,
        user: User,
        dir: PathBuf,
        worker_state: PathBuf,
    ) -> Result<Arc<UserHost>, String> {
        create_private_dir(&dir)?;
        let incarnation = RunnerIncarnation::from_bytes(random_bytes()?);
        let saved = persist::load(&dir.join(WORKSPACE_FILE));
        let state = State::new(incarnation, saved, Instant::now());
        if !state.terminals.is_empty() {
            eprintln!(
                "[daemon] {}: waiting for the shims of {} terminals",
                user.name,
                state.terminals.len()
            );
        }
        Ok(Arc::new(UserHost {
            shared,
            user,
            dir,
            worker_state,
            incarnation,
            state: Mutex::new(state),
            clients: Clients::default(),
            written: Mutex::new(0),
        }))
    }

    pub fn user(&self) -> &User {
        &self.user
    }

    /// The user's own state directory, which their worker keeps and their
    /// `zeughaus.toml` (`close_on_exit`) is in.
    pub fn worker_state_dir(&self) -> &Path {
        &self.worker_state
    }

    /// Whether `terminal` is the user's: started or restored here, and its
    /// shim not gone.
    pub fn knows(&self, terminal: u64) -> bool {
        self.lock().terminals.contains_key(&terminal)
    }

    /// Called on every park of `terminal`'s shim. The first one after the
    /// terminal's start or the daemon's starts the watch of its catalog,
    /// and tells the shim of a terminal closed meanwhile to close.
    pub fn shim_parked(self: &Arc<Self>, terminal: u64) {
        let Some(closing) = self.lock().parked(terminal) else {
            return;
        };
        tokio::spawn(Arc::clone(self).watch(terminal));
        if closing {
            let host = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(e) = host.request_close(terminal).await {
                    eprintln!("[daemon] {}: {e}", host.user.name);
                }
            });
        }
    }

    /// Whether `path` is one of the daemon's own services of a user.
    pub fn serves(path: &str) -> bool {
        matches!(
            path,
            WORKSPACE_PATH
                | ACTIVITY_PATH
                | DAEMON_SPAWN_PATH
                | DAEMON_WAIT_PATH
                | DAEMON_CLOSE_PATH
                | DAEMON_RUNNER_PATH
                | DAEMON_SHIM_SPEC_PATH
                | DAEMON_GRAPHS_PATH
                | DAEMON_WATCH_PATH
        )
    }

    /// Serves one exchange on `path`, which [`UserHost::serves`], for
    /// `caller` with the `access` the router granted; the router lets only
    /// the user's own processes reach the local API.
    pub async fn serve(
        self: Arc<Self>,
        path: String,
        access: Access,
        caller: Caller,
        stream: Duplex,
    ) {
        match path.as_str() {
            WORKSPACE_PATH => {
                let principal = principal_of(&caller);
                control::serve(&self, &self.clients, &principal, access, stream).await;
            }
            ACTIVITY_PATH => self.activity(stream).await,
            path => self.local(path, stream).await,
        }
    }

    /// Starts the reaper: it closes exited shells and sessions as
    /// `close_on_exit` says, drops the status of agents whose process is
    /// gone, and forgets terminals whose shim did not park in time.
    pub fn start(self: &Arc<Self>) {
        tokio::spawn(Arc::clone(self).reap());
    }

    /// Writes the workspace, for the daemon that starts next.
    pub fn save(&self) {
        let (generation, saved) = self.lock().saved();
        self.write(generation, &saved);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the state, and saves it when the change asks for it.
    fn update<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let (result, saved) = {
            let mut state = self.lock();
            let result = change(&mut state);
            (result, state.take_saved())
        };
        if let Some((generation, saved)) = saved {
            self.write(generation, &saved);
        }
        result
    }

    /// Writes a saved state unless a newer one was written already.
    fn write(&self, generation: u64, saved: &SavedWorkspace) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if generation <= *written {
            return;
        }
        let path = self.dir.join(WORKSPACE_FILE);
        if let Err(e) = persist::store(&path, saved) {
            eprintln!("[daemon] cannot save {}: {e}", path.display());
        }
        *written = generation;
    }

    /// The local API.
    async fn local(&self, path: &str, stream: Duplex) {
        match path {
            DAEMON_SPAWN_PATH => {
                answer(stream, |request: SpawnRequest| async move {
                    let terminal = self.spawn(request).await?;
                    Ok(SpawnReply { terminal })
                })
                .await;
            }
            DAEMON_WAIT_PATH => {
                answer(stream, |request: WaitRequest| self.wait(request.terminal)).await;
            }
            DAEMON_CLOSE_PATH => {
                answer(stream, |request: CloseRequest| self.close(request.terminal)).await;
            }
            DAEMON_RUNNER_PATH => {
                answer(stream, |request: RunnerName| async move {
                    self.lock().runner = Some(request.name);
                    Ok(())
                })
                .await;
            }
            DAEMON_SHIM_SPEC_PATH => {
                answer(stream, |request: ShimSpecRequest| async move {
                    self.lock().shim_spec(request.terminal, &self.shared.alias)
                })
                .await;
            }
            DAEMON_GRAPHS_PATH => {
                answer(stream, |update: GraphSync| async move {
                    self.update(|state| state.sync_graphs(update));
                    Ok(())
                })
                .await;
            }
            DAEMON_WATCH_PATH => {
                // Held until the caller leaves or this process ends.
                let Duplex { to: _to, mut from } = stream;
                let mut sink = [0u8; 64];
                while matches!(from.read(&mut sink).await, Ok(n) if n > 0) {}
            }
            other => {
                let Duplex { mut to, .. } = stream;
                finish(
                    &mut to,
                    &Err::<(), _>(format!("the daemon serves no {other}")),
                )
                .await;
            }
        }
    }

    /// Starts a terminal the request places in the workspace.
    async fn spawn(&self, request: SpawnRequest) -> Result<u64, String> {
        let log = random_bytes()?;
        let label = request.label.clone();
        let terminal = self.update(|state| state.spawn_owned(request, log, Instant::now()));
        self.start_shim(terminal)
            .await
            .map_err(|e| format!("cannot start {label}: {e}"))?;
        Ok(terminal)
    }

    /// Starts `terminal`'s shim as the user. A shim that does not start
    /// takes its terminal with it.
    async fn start_shim(&self, terminal: u64) -> Result<(), String> {
        let shared = Arc::clone(&self.shared);
        let user = self.user.clone();
        // The start may wait for the user's systemd manager.
        let started = tokio::task::spawn_blocking(move || {
            let args = spawn::shim_args(terminal, &shared.socket);
            shared
                .spawner
                .spawn_as(&user, &args, &spawn::shim_unit(terminal))
        })
        .await
        .unwrap_or_else(|e| Err(format!("the start failed: {e}")));
        if started.is_err() {
            self.update(|state| state.forget(terminal));
        }
        started
    }

    /// How `terminal`'s child ended, once it did.
    async fn wait(&self, terminal: u64) -> Result<RunExit, String> {
        let waited = self.lock().wait(terminal);
        match waited {
            Waited::Now(exit) => Ok(exit),
            Waited::Later(exit) => exit
                .await
                .map_err(|_| format!("terminal {terminal} is gone without an exit")),
            Waited::Unknown => Err(format!("no terminal {terminal}")),
        }
    }

    /// Closes `terminal`, whatever shows it.
    async fn close(&self, terminal: u64) -> Result<(), String> {
        if !self.update(|state| state.close(terminal)) {
            return Err(format!("no terminal {terminal}"));
        }
        self.request_close(terminal).await
    }

    /// Tells `terminal`'s shim to end its child; the shim exits once that
    /// and its archive allow. A shim not parked now either is told when it
    /// first parks, or is gone, which its watch finds out.
    async fn request_close(&self, terminal: u64) -> Result<(), String> {
        let forward = self.forward(terminal, Access::Control, CLOSE_PATH);
        match self
            .shared
            .pool
            .forward(&self.key(terminal), forward, PARK_WAIT)
            .await
        {
            // The shim took it and ends the exchange.
            Ok(Duplex { mut to, .. }) => {
                let _ = to.shutdown().await;
                Ok(())
            }
            Err((Refusal::Unreachable, _)) => Ok(()),
            Err((reason, message)) => Err(format!(
                "terminal {terminal} did not close: {reason}: {message}"
            )),
        }
    }

    /// Follows `terminal`'s shim through its catalog: its title, its agent's
    /// status and its end. A catalog that ends is opened again; when the
    /// shim then parks no exchange within `PARK_WAIT`, it is gone.
    async fn watch(self: Arc<Self>, terminal: u64) {
        let name = terminal.to_string();
        let mut failing = false;
        while self.knows(terminal) {
            let forward = self.forward(terminal, Access::View, CATALOG_PATH);
            let opened = match self
                .shared
                .pool
                .forward(&self.key(terminal), forward, PARK_WAIT)
                .await
            {
                Ok(duplex) => Catalog::open(&self.shared.runtime, &Opened::new(duplex))
                    .await
                    .map_err(|e| e.to_string()),
                Err((Refusal::Unreachable, _)) => {
                    self.update(|state| state.forget(terminal));
                    return;
                }
                Err((reason, message)) => Err(format!("{reason}: {message}")),
            };
            let mut catalog = match opened {
                Ok(catalog) => catalog,
                Err(e) => {
                    if !failing {
                        eprintln!(
                            "[daemon] {}: terminal {terminal}: no catalog: {e}",
                            self.user.name
                        );
                        failing = true;
                    }
                    tokio::time::sleep(CATALOG_RETRY).await;
                    continue;
                }
            };
            failing = false;
            while let Some(down) = catalog.next().await {
                if let Down::Session(info) = down
                    && info.name == name
                {
                    let seen = Seen::of(&info);
                    self.update(|state| state.seen(terminal, seen));
                }
            }
        }
    }

    /// Writes the whole activity, then every change, until the caller is
    /// gone. The request half carries nothing: a caller that left shows by
    /// the next write failing.
    async fn activity(&self, stream: Duplex) {
        let Duplex { mut to, .. } = stream;
        let (full, mut changes) = self.lock().subscribe();
        let mut update = ActivityUpdate::Full(full);
        loop {
            if write_update(&mut to, &update).await.is_err() {
                return;
            }
            update = match changes.recv().await {
                Ok(entry) => ActivityUpdate::Entry(entry),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let (full, fresh) = self.lock().subscribe();
                    changes = fresh;
                    ActivityUpdate::Full(full)
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
        }
        let _ = to.shutdown().await;
    }

    /// Applies a command of an editor with control access.
    async fn topology(self: &Arc<Self>, command: TopologyCommand) -> CommandOutcome {
        let refused = |reason: String| CommandOutcome::Refused { reason };
        match command {
            TopologyCommand::TakeControl { .. } | TopologyCommand::ReleaseControl { .. } => {
                refused("control of a terminal is taken in its view".to_owned())
            }
            TopologyCommand::ReplayRun { .. } => {
                refused("the host keeps no closed terminal to open again".to_owned())
            }
            TopologyCommand::OpenProject { origin, branch } => {
                match self.open_project(&origin, &branch).await {
                    Ok(revision) => CommandOutcome::Applied { revision },
                    Err(reason) => refused(reason),
                }
            }
            command => self.structural(&command).await,
        }
    }

    async fn structural(self: &Arc<Self>, command: &TopologyCommand) -> CommandOutcome {
        let applied = self.update(|state| {
            state.apply(
                command,
                &mut || Ok((self.pane_shell(), random_bytes()?)),
                Instant::now(),
            )
        });
        let applied = match applied {
            Ok(applied) => applied,
            Err(reason) => return CommandOutcome::Refused { reason },
        };
        for terminal in applied.killed {
            let host = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(e) = host.request_close(terminal).await {
                    eprintln!("[daemon] {}: {e}", host.user.name);
                }
            });
        }
        for terminal in applied.spawned {
            if let Err(e) = self.start_shim(terminal).await {
                return CommandOutcome::Refused {
                    reason: format!("cannot start a shell: {e}"),
                };
            }
        }
        CommandOutcome::Applied {
            revision: applied.revision,
        }
    }

    /// A work shell of `origin` in the project's group; the revision that
    /// shows it.
    async fn open_project(&self, origin: &str, branch: &str) -> Result<u64, String> {
        let request = self.work_shell(origin, branch)?;
        self.spawn(request).await?;
        Ok(self.lock().workspace.revision())
    }

    /// The user's login shell, for a pane.
    fn pane_shell(&self) -> SpawnRequest {
        let (program, args) = login_shell(&self.user);
        SpawnRequest {
            kind: ActivityKind::Shell,
            label: SHELL_LABEL.to_owned(),
            program,
            args,
            cwd: None,
            env: Vec::new(),
            cols: PANE_COLS,
            rows: PANE_ROWS,
            size: SizePolicy::Follow,
            // The pane that asked for it places it.
            placement: Placement::Detached,
            masks: Vec::new(),
            archive: None,
            secrets: SecretDocs::Pane,
        }
    }

    /// A work shell in the checkout of `origin`: `zeughaus-cli work`, which
    /// clones a missing checkout at `branch`, then becomes the user's shell
    /// there. The daemon creates nothing in the user's home: it may run as
    /// root.
    fn work_shell(&self, origin: &str, branch: &str) -> Result<SpawnRequest, String> {
        if cfg!(not(unix)) {
            return Err("work shells need a Unix host".to_owned());
        }
        let root = self.work_root();
        let checkout = checkout_of(&root, origin)?;
        let name = origin.rsplit('/').next().unwrap_or(origin);
        let cwd = [checkout, root].into_iter().find(|dir| dir.is_dir());
        Ok(SpawnRequest {
            kind: ActivityKind::Shell,
            label: format!("~/work/{name}"),
            program: self.shared.cli.to_string_lossy().into_owned(),
            args: vec![
                "work".to_owned(),
                origin.to_owned(),
                "--branch".to_owned(),
                branch.to_owned(),
            ],
            cwd: cwd.map(|dir| dir.to_string_lossy().into_owned()),
            env: Vec::new(),
            cols: PANE_COLS,
            rows: PANE_ROWS,
            size: SizePolicy::Follow,
            placement: Placement::Project(origin.to_owned()),
            masks: Vec::new(),
            archive: None,
            secrets: SecretDocs::Work(origin.to_owned()),
        })
    }

    /// Where the user's checkouts live: `$ZEUGHAUS_WORK` of a daemon that
    /// runs as the user, else `~/work`; a daemon that serves every user
    /// knows their passwd home alone.
    fn work_root(&self) -> PathBuf {
        if !self.shared.root
            && let Some(root) = std::env::var_os("ZEUGHAUS_WORK").filter(|root| !root.is_empty())
        {
            return PathBuf::from(root);
        }
        self.user.home.join("work")
    }

    async fn reap(self: Arc<Self>) {
        let mut tick = tokio::time::interval(REAP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sweep: u64 = 0;
        loop {
            tick.tick().await;
            if sweep.is_multiple_of(AGENT_CHECK_SWEEPS) {
                self.reap_agents();
            }
            sweep = sweep.wrapping_add(1);
            for terminal in self.update(|state| state.unparked(Instant::now())) {
                eprintln!(
                    "[daemon] {}: terminal {terminal} is gone: its shim did not park within {} s",
                    self.user.name,
                    PARK_DEADLINE.as_secs()
                );
            }
            let exited = self.update(State::newly_exited);
            if exited.is_empty() {
                continue;
            }
            let policy = close::policy(&self.worker_state);
            for exited in exited {
                if !close::closes(policy, &exited.exit, exited.kind, exited.archived) {
                    continue;
                }
                let host = Arc::clone(&self);
                tokio::spawn(async move {
                    if let Err(e) = host.close(exited.terminal).await {
                        eprintln!("[daemon] {}: {e}", host.user.name);
                    }
                });
            }
        }
    }

    /// Drops the status of every agent on this host whose process is gone:
    /// one killed without saying so leaves its last status behind.
    #[cfg(unix)]
    fn reap_agents(&self) {
        self.update(|state| state.reap_agents(local_hostname(), process_gone));
    }

    /// Windows: an agent's process is not looked for.
    #[cfg(not(unix))]
    fn reap_agents(&self) {}

    fn key(&self, terminal: u64) -> Key {
        (self.user.name.clone(), Service::Session(terminal))
    }

    /// A forward of the daemon itself, as the user, to `terminal`'s shim.
    fn forward(&self, terminal: u64, access: Access, path: &str) -> Forward {
        Forward {
            caller: Caller::Local { uid: self.user.uid },
            to: Address {
                user: Some(self.user.name.clone()),
                service: Service::Session(terminal),
            },
            access,
            path: path.to_owned(),
        }
    }
}

impl Control for UserHost {
    fn owner(&self) -> &str {
        &self.user.name
    }

    fn incarnation(&self) -> RunnerIncarnation {
        self.incarnation
    }

    fn profiles(&self) -> Vec<(u32, String)> {
        vec![(ProfileId::DEFAULT.0, SHELL_LABEL.to_owned())]
    }

    fn snapshot(&self) -> WorkspaceSnapshot {
        self.lock().snapshot()
    }

    fn revisions(&self) -> watch::Receiver<u64> {
        self.lock().revision.subscribe()
    }

    async fn command(self: Arc<Self>, command: TopologyCommand) -> CommandOutcome {
        self.topology(command).await
    }
}

/// Answers one request of the local API: reads its frame, writes the
/// `Result` `handle` makes of it, and ends.
async fn answer<Req, Resp, Fut>(stream: Duplex, handle: impl FnOnce(Req) -> Fut)
where
    Req: DeserializeOwned,
    Resp: Serialize,
    Fut: Future<Output = Result<Resp, String>>,
{
    let Duplex { mut to, mut from } = stream;
    let reply = match daemon::read::<_, Req>(&mut from).await {
        Ok(Some(request)) => handle(request).await,
        Ok(None) => Err("the request is missing".to_owned()),
        Err(e) => Err(e),
    };
    finish(&mut to, &reply).await;
}

/// Writes the one reply of a local API exchange and ends it. A caller that
/// left is nobody to tell.
async fn finish<Resp: Serialize>(
    to: &mut Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    reply: &Result<Resp, String>,
) {
    if daemon::write(to, reply).await.is_ok() {
        let _ = to.shutdown().await;
    }
}

/// What the replies a workspace remembers and its logs call a caller.
fn principal_of(caller: &Caller) -> String {
    match caller {
        Caller::Key(key)
        | Caller::Ci {
            on_behalf: Some(key),
            ..
        } => key.clone(),
        Caller::Local { uid } => format!("local:{uid}"),
        Caller::Ci {
            ci,
            on_behalf: None,
        } => format!("ci:{ci}"),
    }
}

/// A stream opened already, which a kraxn client's dial hands over.
struct Opened(Mutex<Option<Duplex>>);

impl Opened {
    fn new(duplex: Duplex) -> Opened {
        Opened(Mutex::new(Some(duplex)))
    }
}

impl Dial for Opened {
    fn open(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Duplex, kraxn_weida::Error>> + Send + '_>> {
        let duplex = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        Box::pin(async move {
            duplex.ok_or_else(|| kraxn_weida::Error::Io(std::io::ErrorKind::NotConnected.into()))
        })
    }
}

/// A terminal of the user, from its start (or the daemon's) until its shim
/// is gone.
struct Terminal {
    label: String,
    kind: ActivityKind,
    /// Unix seconds.
    started: u64,
    /// Whether a CI archives its log: its shim ends by itself once the CI
    /// holds the end.
    archived: bool,
    /// What its shim runs: held from the start until the shim parks, which
    /// it does after it asked for it; never saved.
    spec: Option<Spec>,
    /// Until the shim parks: when the terminal is given up.
    deadline: Option<Instant>,
    /// Whether a catalog watch follows the shim.
    watched: bool,
    /// The workspace let go of it: its shim is told to close, and the
    /// terminal is forgotten once the shim is gone.
    closing: bool,
    /// The child's title; empty until it sets one.
    title: String,
    agent: Option<AgentStatus>,
    /// The `at` of an agent status whose process is gone: no status is
    /// reported until the agent reports a new one.
    agent_gone: Option<u64>,
    /// How the child ended, and when, in Unix seconds.
    exit: Option<(RunExit, u64)>,
    /// Whether the reaper has seen the exit.
    exit_seen: bool,
    /// `/daemon/wait` exchanges waiting for the exit.
    waiters: Vec<oneshot::Sender<RunExit>>,
}

impl Terminal {
    fn new(
        label: String,
        kind: ActivityKind,
        started: u64,
        archived: bool,
        deadline: Instant,
    ) -> Terminal {
        Terminal {
            label,
            kind,
            started,
            archived,
            spec: None,
            deadline: Some(deadline),
            watched: false,
            closing: false,
            title: String::new(),
            agent: None,
            agent_gone: None,
            exit: None,
            exit_seen: false,
            waiters: Vec::new(),
        }
    }

    /// What a tab named after it shows: the child's title once it set one.
    fn title(&self) -> &str {
        if self.title.is_empty() {
            &self.label
        } else {
            &self.title
        }
    }

    /// What the activity says of it while it lives.
    fn entry(&self, terminal: u64) -> ActivityEntry {
        let (state, ended, code, killed) = match self.exit {
            Some((exit, at)) => (ActivityState::Exited, Some(at), exit.code, was_killed(exit)),
            None => (ActivityState::Running, None, None, false),
        };
        ActivityEntry {
            terminal,
            run: None,
            kind: self.kind,
            label: self.label.clone(),
            state,
            started: self.started,
            ended,
            code,
            killed,
            agent: self
                .agent
                .clone()
                .filter(|agent| self.agent_gone != Some(agent.at)),
        }
    }
}

/// Whether a child that ended so counts as killed: by a signal, or by its
/// terminal's close.
fn was_killed(exit: RunExit) -> bool {
    exit.killed || exit.code.is_none()
}

/// What the daemon takes from a shim's catalog entry.
#[derive(Default)]
struct Seen {
    title: String,
    agent: Option<AgentStatus>,
    /// Set once the log ended.
    exit: Option<RunExit>,
}

impl Seen {
    fn of(info: &SessionInfo) -> Seen {
        Seen {
            title: info.title.clone(),
            agent: info
                .user_vars
                .get(AGENT_VAR)
                .map(String::as_str)
                .and_then(agent_status),
            exit: info.finished.map(|_| {
                info.annotations
                    .get(EXIT_ANNOTATION)
                    .map(String::as_str)
                    .and_then(RunExit::from_annotation)
                    .unwrap_or(KILLED)
            }),
        }
    }
}

/// The status in an agent's user variable: base64 of the plugin's JSON, as
/// the terminal received it.
fn agent_status(value: &str) -> Option<AgentStatus> {
    let json = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    AgentStatus::parse(std::str::from_utf8(&json).ok()?)
}

/// The document's graphs, as far as the panes that show them care.
#[derive(Default)]
struct Graphs {
    /// The worker's top-level graphs that had their chance at a tab since
    /// the daemon started: after a restart, every graph no pane shows gets
    /// a tab again.
    seen: BTreeSet<u64>,
    /// Every node's display name, for tabs named after a graph.
    names: BTreeMap<u64, String>,
    /// Every node id of the document; `None` until the worker's first sync.
    exists: Option<BTreeSet<u64>>,
}

/// What a structural command did besides its revision.
struct Structural {
    revision: u64,
    /// The terminals it started: their shims start next.
    spawned: Vec<u64>,
    /// The terminals whose panes it closed: their shims are told to close.
    killed: Vec<u64>,
}

/// A terminal whose exit the reaper has not seen yet.
#[derive(Debug, PartialEq)]
struct Exited {
    terminal: u64,
    exit: RunExit,
    kind: ActivityKind,
    archived: bool,
}

/// The answer to `/daemon/wait`.
enum Waited {
    Now(RunExit),
    Later(oneshot::Receiver<RunExit>),
    Unknown,
}

/// Everything of the user the daemon changes, under one lock.
struct State {
    workspace: Workspace,
    terminals: BTreeMap<u64, Terminal>,
    /// The next terminal id: no id is used twice for a user, across
    /// restarts too.
    next_terminal: u64,
    graphs: Graphs,
    /// The newest closed terminals, oldest first.
    closed: VecDeque<ActivityEntry>,
    /// The CI's name for the user's worker, which shims started from now
    /// on carry as `ZEUGHAUS_RUNNER`.
    runner: Option<String>,
    /// The workspace revision, for control exchanges to wake on.
    revision: watch::Sender<u64>,
    /// Every change of an activity entry.
    changes: broadcast::Sender<ActivityEntry>,
    /// Whether the saved file is behind.
    dirty: bool,
    /// Counts the saved states taken: an older one is never written over a
    /// newer one.
    generation: u64,
}

impl State {
    /// A user's state: the saved workspace around the terminals it names,
    /// each waiting for its shim to park by `now` + [`PARK_DEADLINE`].
    fn new(incarnation: RunnerIncarnation, saved: Option<SavedWorkspace>, now: Instant) -> State {
        let (workspace, terminals, next_terminal) = match saved {
            None => (Workspace::new(incarnation), BTreeMap::new(), 1),
            Some(saved) => {
                let listed: BTreeSet<TerminalId> = saved.terminals.iter().map(|t| t.id).collect();
                let workspace = Workspace::restore(incarnation, &saved, |t| listed.contains(&t));
                let terminals: BTreeMap<u64, Terminal> = saved
                    .terminals
                    .into_iter()
                    .map(|t| {
                        let mut terminal = Terminal::new(
                            t.label,
                            t.kind,
                            t.started,
                            t.archived,
                            now + PARK_DEADLINE,
                        );
                        // The workspace had let go of it before the restart:
                        // its shim is told to close again when it parks.
                        terminal.closing = !workspace.knows(t.id);
                        (t.id.0, terminal)
                    })
                    .collect();
                let next = terminals
                    .keys()
                    .next_back()
                    .map_or(1, |last| last + 1)
                    .max(saved.next_terminal);
                (workspace, terminals, next)
            }
        };
        let (revision, _) = watch::channel(workspace.revision());
        let (changes, _) = broadcast::channel(ACTIVITY_BACKLOG);
        State {
            workspace,
            terminals,
            next_terminal,
            graphs: Graphs::default(),
            closed: VecDeque::new(),
            runner: None,
            revision,
            changes,
            dirty: false,
            generation: 0,
        }
    }

    /// Tells the control exchanges of the workspace's revision.
    fn publish(&self) {
        let revision = self.workspace.revision();
        self.revision.send_if_modified(|current| {
            let newer = revision > *current;
            if newer {
                *current = revision;
            }
            newer
        });
    }

    fn snapshot(&self) -> WorkspaceSnapshot {
        self.workspace.snapshot(
            &|t| self.terminals.get(&t.0).map(|t| t.title().to_owned()),
            &|graph| self.graphs.names.get(&graph).cloned(),
        )
    }

    /// Every live terminal, newest first, then the closed ones, newest
    /// first.
    fn activity(&self) -> Vec<ActivityEntry> {
        let mut entries: Vec<ActivityEntry> =
            self.terminals.iter().map(|(n, t)| t.entry(*n)).collect();
        entries.sort_by_key(|entry| Reverse((entry.started, entry.terminal)));
        entries.extend(self.closed.iter().rev().cloned());
        entries
    }

    /// The whole activity, and every change after it.
    fn subscribe(&self) -> (Vec<ActivityEntry>, broadcast::Receiver<ActivityEntry>) {
        (self.activity(), self.changes.subscribe())
    }

    /// The saved state, numbered, when the file is behind.
    fn take_saved(&mut self) -> Option<(u64, SavedWorkspace)> {
        self.dirty.then(|| self.saved())
    }

    /// The saved state, numbered.
    fn saved(&mut self) -> (u64, SavedWorkspace) {
        self.dirty = false;
        self.generation += 1;
        let terminals = self
            .terminals
            .iter()
            .map(|(n, t)| SavedTerminal {
                id: TerminalId(*n),
                label: t.label.clone(),
                kind: t.kind,
                started: t.started,
                archived: t.archived,
            })
            .collect();
        (
            self.generation,
            self.workspace.to_saved(self.next_terminal, terminals),
        )
    }

    /// Registers a terminal its request places in the workspace; its shim
    /// is started next.
    fn spawn_owned(&mut self, request: SpawnRequest, log: [u8; 16], now: Instant) -> u64 {
        let terminal = self.next_terminal;
        self.next_terminal += 1;
        self.workspace
            .add_owned(TerminalId(terminal), request.placement.clone());
        self.register(terminal, (request, log), now);
        self.publish();
        terminal
    }

    /// Registers `terminal` to run `spec`: reported running, saved, and
    /// given until `now` + [`PARK_DEADLINE`] for its shim to park.
    fn register(&mut self, terminal: u64, spec: Spec, now: Instant) {
        let request = &spec.0;
        let mut entry = Terminal::new(
            request.label.clone(),
            request.kind,
            now_secs(),
            request.archive.is_some(),
            now + PARK_DEADLINE,
        );
        entry.spec = Some(spec);
        emit(&self.changes, entry.entry(terminal));
        self.terminals.insert(terminal, entry);
        self.dirty = true;
    }

    /// Applies a structural command. A terminal it needs runs what `spec`
    /// makes: the user's shell.
    fn apply(
        &mut self,
        command: &TopologyCommand,
        spec: &mut dyn FnMut() -> Result<Spec, String>,
        now: Instant,
    ) -> Result<Structural, String> {
        self.known_graph(command)?;
        let mut specs: Vec<(u64, Spec)> = Vec::new();
        let next = &mut self.next_terminal;
        let applied = self.workspace.apply(command, &mut |profile| {
            if profile != ProfileId::DEFAULT {
                return Err(format!("no profile {}", profile.0));
            }
            let terminal = *next;
            specs.push((terminal, spec()?));
            *next += 1;
            Ok(TerminalId(terminal))
        })?;
        let spawned = specs.iter().map(|(terminal, _)| *terminal).collect();
        for (terminal, spec) in specs {
            self.register(terminal, spec, now);
        }
        let mut killed = Vec::new();
        for terminal in applied.killed {
            if let Some(entry) = self.terminals.get_mut(&terminal.0) {
                entry.closing = true;
                killed.push(terminal.0);
            }
        }
        self.dirty = true;
        self.publish();
        Ok(Structural {
            revision: self.workspace.revision(),
            spawned,
            killed,
        })
    }

    /// Refuses to open a graph the document does not hold, which would be
    /// a pane with nothing to show. Before the worker's first sync nothing
    /// is known and everything is let through; a sync removes the pane if
    /// the graph turns out to be gone.
    fn known_graph(&self, command: &TopologyCommand) -> Result<(), String> {
        if let TopologyCommand::OpenGraph { graph } = command
            && self
                .graphs
                .exists
                .as_ref()
                .is_some_and(|ids| !ids.contains(graph))
        {
            return Err(format!("no graph {graph}"));
        }
        Ok(())
    }

    /// Brings the graph panes in line with the worker's document, as
    /// [`Workspace::sync_graphs`] describes, and keeps the names tabs are
    /// titled with and the ids `OpenGraph` is checked against.
    fn sync_graphs(&mut self, update: GraphSync) {
        let changed =
            self.workspace
                .sync_graphs(&update, &self.graphs.names, &mut self.graphs.seen);
        self.graphs.names = update.names;
        self.graphs.exists = Some(update.exists);
        if changed {
            self.dirty = true;
            self.publish();
        }
    }

    /// Lets the workspace let go of `terminal`, whatever shows it, and marks
    /// it closing; false when there is no such terminal.
    fn close(&mut self, terminal: u64) -> bool {
        let Some(entry) = self.terminals.get_mut(&terminal) else {
            return false;
        };
        entry.closing = true;
        if self.workspace.remove_terminal(TerminalId(terminal)) {
            self.dirty = true;
            self.publish();
        }
        true
    }

    /// `terminal`'s shim parked: it has its spec, and the deadline is off.
    /// The first park answers whether the terminal is closing, for the
    /// watch it starts; every later one nothing.
    fn parked(&mut self, terminal: u64) -> Option<bool> {
        let entry = self.terminals.get_mut(&terminal)?;
        entry.spec = None;
        entry.deadline = None;
        if entry.watched {
            return None;
        }
        entry.watched = true;
        Some(entry.closing)
    }

    /// What `terminal`'s catalog entry says now: a new title renames the tab
    /// named after it, a new agent status and the exit are activity, and
    /// the exit answers the waiters.
    fn seen(&mut self, terminal: u64, seen: Seen) {
        let Some(entry) = self.terminals.get_mut(&terminal) else {
            return;
        };
        let retitled = entry.title != seen.title;
        if retitled {
            entry.title = seen.title;
        }
        let mut changed = false;
        if entry.agent != seen.agent {
            entry.agent = seen.agent;
            changed = true;
        }
        let mut answered = None;
        if entry.exit.is_none()
            && let Some(exit) = seen.exit
        {
            entry.exit = Some((exit, now_secs()));
            answered = Some((exit, std::mem::take(&mut entry.waiters)));
            changed = true;
        }
        let activity = changed.then(|| entry.entry(terminal));
        if let Some((exit, waiters)) = answered {
            for waiter in waiters {
                let _ = waiter.send(exit);
            }
        }
        if retitled && self.workspace.title_changed(TerminalId(terminal)) {
            self.publish();
        }
        if let Some(activity) = activity {
            emit(&self.changes, activity);
        }
    }

    /// Forgets `terminal`, whose shim is gone or never came: its pane goes
    /// like a closed one, its waiters get its exit (killed when none is
    /// known), and it is reported closed.
    fn forget(&mut self, terminal: u64) {
        let Some(entry) = self.terminals.remove(&terminal) else {
            return;
        };
        if self.workspace.remove_terminal(TerminalId(terminal)) {
            self.publish();
        }
        self.dirty = true;
        let exit = entry.exit.map_or(KILLED, |(exit, _)| exit);
        for waiter in entry.waiters {
            let _ = waiter.send(exit);
        }
        let closed = ActivityEntry {
            terminal,
            run: None,
            kind: entry.kind,
            label: entry.label,
            state: ActivityState::Closed,
            started: entry.started,
            ended: Some(now_secs()),
            code: exit.code,
            killed: was_killed(exit),
            agent: None,
        };
        self.closed.push_back(closed.clone());
        while self.closed.len() > CLOSED_KEPT {
            self.closed.pop_front();
        }
        emit(&self.changes, closed);
    }

    /// Forgets the terminals whose shim did not park by their deadline.
    fn unparked(&mut self, now: Instant) -> Vec<u64> {
        let late: Vec<u64> = self
            .terminals
            .iter()
            .filter(|(_, entry)| entry.deadline.is_some_and(|at| now >= at))
            .map(|(terminal, _)| *terminal)
            .collect();
        for &terminal in &late {
            self.forget(terminal);
        }
        late
    }

    /// The exits the reaper has not seen, of terminals the workspace still
    /// shows: a closing one closes anyway.
    fn newly_exited(&mut self) -> Vec<Exited> {
        let mut exited = Vec::new();
        for (terminal, entry) in &mut self.terminals {
            let Some((exit, _)) = entry.exit else {
                continue;
            };
            if entry.exit_seen {
                continue;
            }
            entry.exit_seen = true;
            if !entry.closing {
                exited.push(Exited {
                    terminal: *terminal,
                    exit,
                    kind: entry.kind,
                    archived: entry.archived,
                });
            }
        }
        exited
    }

    /// Drops the status of every running agent of `host` whose process
    /// `gone` says is gone.
    #[cfg(unix)]
    fn reap_agents(&mut self, host: &str, gone: impl Fn(u32) -> bool) {
        for (terminal, entry) in &mut self.terminals {
            let Some(status) = &entry.agent else {
                continue;
            };
            if entry.exit.is_some()
                || entry.agent_gone == Some(status.at)
                || status.host != host
                || !status.pid.is_some_and(&gone)
            {
                continue;
            }
            entry.agent_gone = Some(status.at);
            emit(&self.changes, entry.entry(*terminal));
        }
    }

    /// How `terminal`'s child ended: now, once known, or from the closed
    /// terminals the activity keeps.
    fn wait(&mut self, terminal: u64) -> Waited {
        if let Some(entry) = self.terminals.get_mut(&terminal) {
            if let Some((exit, _)) = entry.exit {
                return Waited::Now(exit);
            }
            let (tx, rx) = oneshot::channel();
            entry.waiters.retain(|waiter| !waiter.is_closed());
            entry.waiters.push(tx);
            return Waited::Later(rx);
        }
        self.closed
            .iter()
            .rev()
            .find(|entry| entry.terminal == terminal)
            .map_or(Waited::Unknown, |entry| {
                Waited::Now(RunExit {
                    code: entry.code,
                    killed: entry.killed,
                })
            })
    }

    /// What `terminal`'s shim runs, while the daemon holds it.
    fn shim_spec(&self, terminal: u64, host: &str) -> Result<ShimSpec, String> {
        let entry = self
            .terminals
            .get(&terminal)
            .ok_or_else(|| format!("no terminal {terminal}"))?;
        let (spawn, log) = entry
            .spec
            .clone()
            .ok_or_else(|| format!("terminal {terminal} started already"))?;
        Ok(ShimSpec {
            spawn,
            log,
            terminal,
            annotations: BTreeMap::new(),
            ci_runner: self.runner.clone(),
            host: host.to_owned(),
        })
    }
}

/// Hands a change of the activity to every `/activity` reader; without one
/// there is nobody to tell.
fn emit(changes: &broadcast::Sender<ActivityEntry>, entry: ActivityEntry) {
    let _ = changes.send(entry);
}

/// The user's login shell, as a terminal emulator starts it: the passwd
/// shell when it is an executable file, else `/bin/sh`, with `-l`, which
/// every common shell takes for a login shell (a request carries no
/// `argv[0]` to mark one).
#[cfg(unix)]
fn login_shell(user: &User) -> (String, Vec<String>) {
    use std::os::unix::fs::PermissionsExt;

    let usable = !user.shell.is_empty()
        && std::fs::metadata(&user.shell)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    let shell = if usable {
        user.shell.clone()
    } else {
        "/bin/sh".to_owned()
    };
    (shell, vec!["-l".to_owned()])
}

/// Windows: `%ComSpec%`, else `cmd.exe`.
#[cfg(not(unix))]
fn login_shell(_user: &User) -> (String, Vec<String>) {
    let shell = std::env::var("ComSpec")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "cmd.exe".to_owned());
    (shell, Vec::new())
}

/// The user's directory under the daemon's state: the daemon's alone.
fn create_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// Sixteen bytes from the OS: a log's id, a workspace's incarnation.
fn random_bytes() -> Result<[u8; 16], String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random bytes: {e}"))?;
    Ok(bytes)
}

/// Unix seconds now.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// This host's name, as an agent on it reports it.
#[cfg(unix)]
fn local_hostname() -> &'static str {
    static HOST: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut buf = [0_u8; 256];
        // SAFETY: the buffer is valid for its length; gethostname writes at
        // most that many bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc != 0 {
            return String::new();
        }
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..len]).into_owned()
    });
    &HOST
}

/// Whether no process `pid` exists.
#[cfg(unix)]
fn process_gone(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe { libc::kill(pid, 0) };
    rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use zeughaus_link::AgentState;

    use super::*;

    fn fresh() -> State {
        State::new(RunnerIncarnation::from_bytes([7; 16]), None, Instant::now())
    }

    fn request(kind: ActivityKind, placement: Placement) -> SpawnRequest {
        SpawnRequest {
            kind,
            label: "job".to_owned(),
            program: "/bin/true".to_owned(),
            args: Vec::new(),
            cwd: None,
            env: vec![("TOKEN".to_owned(), "s3cret-token".to_owned())],
            cols: 80,
            rows: 24,
            size: SizePolicy::Fixed,
            placement,
            masks: vec!["s3cret-token".to_owned()],
            archive: None,
            secrets: SecretDocs::None,
        }
    }

    fn user_shell() -> Result<Spec, String> {
        Ok((request(ActivityKind::Shell, Placement::Detached), [5; 16]))
    }

    fn exited(code: i32) -> Seen {
        Seen {
            exit: Some(RunExit {
                code: Some(code),
                killed: false,
            }),
            ..Seen::default()
        }
    }

    fn states(entries: &[ActivityEntry]) -> Vec<(u64, ActivityState)> {
        entries
            .iter()
            .map(|entry| (entry.terminal, entry.state))
            .collect()
    }

    #[test]
    fn a_spawned_terminal_is_placed_as_its_request_says() {
        let mut state = fresh();
        let now = Instant::now();
        let job = state.spawn_owned(
            request(ActivityKind::Job, Placement::Detached),
            [1; 16],
            now,
        );
        let run = state.spawn_owned(
            request(ActivityKind::Trigger, Placement::Triggered),
            [2; 16],
            now,
        );
        let plan = state.spawn_owned(
            request(
                ActivityKind::Session,
                Placement::Project("h/o/zeughaus".to_owned()),
            ),
            [3; 16],
            now,
        );
        assert_eq!([job, run, plan], [1, 2, 3]);
        let snapshot = state.snapshot();
        assert_eq!(
            snapshot
                .detached
                .iter()
                .map(|d| d.terminal)
                .collect::<Vec<_>>(),
            [TerminalId(job)]
        );
        let groups: Vec<(String, Vec<TerminalId>)> = snapshot
            .groups()
            .map(|group| {
                let shown = group.tabs.iter().flat_map(|tab| tab.root.terminals());
                (group.name.clone(), shown.collect())
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("Triggered".to_owned(), vec![TerminalId(run)]),
                ("zeughaus".to_owned(), vec![TerminalId(plan)]),
            ]
        );
        assert_eq!(*state.revision.borrow(), state.workspace.revision());

        // The counter is saved; what a shim runs is not.
        let (_, saved) = state.take_saved().expect("a start is saved");
        assert_eq!(saved.next_terminal, 4);
        let text = serde_json::to_string(&saved).expect("serializes");
        assert!(!text.contains("s3cret-token"), "{text}");
    }

    #[test]
    fn a_shim_gets_its_spec_until_it_parks_and_one_watch_follows_it() {
        let mut state = fresh();
        let terminal = state.spawn_owned(
            request(ActivityKind::CiJob, Placement::Detached),
            [9; 16],
            Instant::now(),
        );
        let spec = state.shim_spec(terminal, "home-a").expect("held");
        assert_eq!(
            (spec.terminal, spec.log, spec.host.as_str(), spec.ci_runner),
            (terminal, [9; 16], "home-a", None)
        );
        assert!(spec.annotations.is_empty());
        state.runner = Some("home-a-zeughaus".to_owned());
        let spec = state.shim_spec(terminal, "home-a").expect("held");
        assert_eq!(spec.ci_runner.as_deref(), Some("home-a-zeughaus"));

        assert_eq!(state.parked(terminal), Some(false));
        assert_eq!(state.parked(terminal), None, "one watch per shim");
        assert!(
            state.shim_spec(terminal, "home-a").is_err(),
            "the shim has it"
        );
        assert!(state.shim_spec(99, "home-a").is_err());
        assert_eq!(state.parked(99), None);
    }

    #[test]
    fn the_activity_lists_every_terminal_first_and_then_each_change() {
        let mut state = fresh();
        let now = Instant::now();
        let older = state.spawn_owned(
            request(ActivityKind::Job, Placement::Detached),
            [1; 16],
            now,
        );
        let newer = state.spawn_owned(
            request(ActivityKind::Session, Placement::Triggered),
            [2; 16],
            now,
        );
        let (full, mut changes) = state.subscribe();
        assert_eq!(
            states(&full),
            [
                (newer, ActivityState::Running),
                (older, ActivityState::Running)
            ]
        );

        state.seen(older, exited(3));
        let entry = changes.try_recv().expect("the exit");
        assert_eq!(
            (entry.terminal, entry.state, entry.code, entry.killed),
            (older, ActivityState::Exited, Some(3), false)
        );
        state.seen(older, exited(3));
        assert!(changes.try_recv().is_err(), "the same entry is no change");

        state.forget(older);
        let entry = changes.try_recv().expect("the close");
        assert_eq!(
            (entry.terminal, entry.state, entry.code),
            (older, ActivityState::Closed, Some(3))
        );

        let (full, _) = state.subscribe();
        assert_eq!(
            states(&full),
            [
                (newer, ActivityState::Running),
                (older, ActivityState::Closed)
            ]
        );
        assert!(full.iter().all(|entry| entry.run.is_none()));
    }

    #[test]
    fn a_terminal_whose_shim_does_not_park_in_time_is_forgotten() {
        let mut before = fresh();
        let now = Instant::now();
        let command = TopologyCommand::NewTerminalTab {
            profile: ProfileId::DEFAULT,
        };
        let applied = before
            .apply(&command, &mut user_shell, now)
            .expect("applied");
        assert_eq!(applied.spawned.len(), 1);
        let shell = applied.spawned[0];
        let job = before.spawn_owned(
            request(ActivityKind::Job, Placement::Detached),
            [1; 16],
            now,
        );
        let closed = before.spawn_owned(
            request(ActivityKind::Session, Placement::Triggered),
            [2; 16],
            now,
        );
        assert!(before.close(closed));
        let (_, saved) = before.saved();

        // A daemon that starts from the file waits for the three shims.
        let start = Instant::now();
        let mut state = State::new(RunnerIncarnation::from_bytes([8; 16]), Some(saved), start);
        let Waited::Later(mut waited) = state.wait(job) else {
            panic!("the job runs");
        };
        let (_, mut changes) = state.subscribe();
        assert_eq!(state.parked(shell), Some(false));
        assert_eq!(
            state.parked(closed),
            Some(true),
            "closed before the restart: told to close again"
        );
        assert!(
            state
                .unparked(start + PARK_DEADLINE - Duration::from_secs(1))
                .is_empty()
        );
        assert_eq!(state.unparked(start + PARK_DEADLINE), [job]);
        assert_eq!(waited.try_recv(), Ok(KILLED));
        let entry = changes.try_recv().expect("the close");
        assert_eq!(
            (entry.terminal, entry.state, entry.killed),
            (job, ActivityState::Closed, true)
        );
        assert!(
            state.snapshot().detached.is_empty(),
            "its place went with it"
        );
        assert!(state.terminals.contains_key(&shell) && state.terminals.contains_key(&closed));
        assert_eq!(state.next_terminal, 4, "ids go on where they were");
    }

    #[test]
    fn an_exit_meets_the_close_policy_once_unless_the_terminal_closes_anyway() {
        let mut state = fresh();
        let now = Instant::now();
        let shell = state.spawn_owned(
            request(ActivityKind::Shell, Placement::Triggered),
            [1; 16],
            now,
        );
        let mut archived = request(ActivityKind::Session, Placement::Triggered);
        archived.archive = Some("sha256:ci".to_owned());
        let session = state.spawn_owned(archived, [2; 16], now);
        let closing = state.spawn_owned(
            request(ActivityKind::Session, Placement::Triggered),
            [3; 16],
            now,
        );
        assert!(state.close(closing));
        assert!(state.newly_exited().is_empty());

        for terminal in [shell, session, closing] {
            state.seen(terminal, exited(0));
        }
        let ok = RunExit {
            code: Some(0),
            killed: false,
        };
        assert_eq!(
            state.newly_exited(),
            [
                Exited {
                    terminal: shell,
                    exit: ok,
                    kind: ActivityKind::Shell,
                    archived: false,
                },
                Exited {
                    terminal: session,
                    exit: ok,
                    kind: ActivityKind::Session,
                    archived: true,
                },
            ]
        );
        assert!(state.newly_exited().is_empty(), "once");
    }

    #[test]
    fn a_wait_ends_with_the_exit_and_outlives_the_terminal() {
        let mut state = fresh();
        let terminal = state.spawn_owned(
            request(ActivityKind::Job, Placement::Detached),
            [1; 16],
            Instant::now(),
        );
        let Waited::Later(mut waited) = state.wait(terminal) else {
            panic!("it runs");
        };
        assert!(waited.try_recv().is_err());
        state.seen(terminal, exited(2));
        let failed = RunExit {
            code: Some(2),
            killed: false,
        };
        assert_eq!(waited.try_recv(), Ok(failed));
        assert!(matches!(state.wait(terminal), Waited::Now(exit) if exit == failed));
        state.forget(terminal);
        assert!(
            matches!(state.wait(terminal), Waited::Now(exit) if exit == failed),
            "from the closed terminals"
        );
        assert!(matches!(state.wait(99), Waited::Unknown));
    }

    #[test]
    fn a_pane_command_starts_a_shell_and_closing_its_pane_closes_it() {
        let mut state = fresh();
        let now = Instant::now();
        let command = TopologyCommand::NewTerminalTab {
            profile: ProfileId::DEFAULT,
        };
        let applied = state
            .apply(&command, &mut user_shell, now)
            .expect("applied");
        assert_eq!(applied.spawned, [1]);
        assert!(applied.killed.is_empty());
        assert!(state.terminals[&1].spec.is_some(), "held for its shim");

        let snapshot = state.snapshot();
        let tab = snapshot.tabs().next().expect("its tab");
        assert_eq!(
            tab.title, "job",
            "named after its label until it sets a title"
        );
        let pane = tab.root.leaves()[0].0;
        let applied = state
            .apply(
                &TopologyCommand::ClosePane { pane },
                &mut || Err("no shell".to_owned()),
                now,
            )
            .expect("applied");
        assert_eq!(applied.killed, [1]);
        assert!(state.terminals[&1].closing, "known until its shim is gone");
        assert_eq!(state.snapshot().tabs().count(), 0);

        let other = TopologyCommand::NewTerminalTab {
            profile: ProfileId(3),
        };
        assert!(state.apply(&other, &mut user_shell, now).is_err());
        assert_eq!(state.terminals.len(), 1, "a refused command starts nothing");
    }

    #[test]
    fn a_title_renames_the_tab_named_after_it_and_is_not_saved() {
        let mut state = fresh();
        let terminal = state.spawn_owned(
            request(ActivityKind::Trigger, Placement::Triggered),
            [1; 16],
            Instant::now(),
        );
        let _ = state.take_saved();
        let revision = state.workspace.revision();
        let title = |state: &State| {
            let snapshot = state.snapshot();
            snapshot.tabs().next().expect("its tab").title.clone()
        };
        assert_eq!(title(&state), "job");
        state.seen(
            terminal,
            Seen {
                title: "vim".to_owned(),
                ..Seen::default()
            },
        );
        assert_eq!(title(&state), "vim");
        assert_eq!(*state.revision.borrow(), revision + 1);
        assert!(state.take_saved().is_none(), "a title is not saved");
    }

    #[cfg(unix)]
    #[test]
    fn an_agent_is_reported_until_its_process_is_gone() {
        let status = |at: u64| {
            let json = format!(r#"{{"v":1,"state":"working","at":{at},"pid":42,"host":"box"}}"#);
            agent_status(&base64::engine::general_purpose::STANDARD.encode(json))
        };
        assert_eq!(
            status(5).map(|status| status.state),
            Some(AgentState::Working)
        );
        assert_eq!(agent_status("not base64!"), None);

        let mut state = fresh();
        let terminal = state.spawn_owned(
            request(ActivityKind::Session, Placement::Triggered),
            [1; 16],
            Instant::now(),
        );
        let (_, mut changes) = state.subscribe();
        let reported = |seen: Seen, state: &mut State| state.seen(terminal, seen);
        reported(
            Seen {
                agent: status(5),
                ..Seen::default()
            },
            &mut state,
        );
        let entry = changes.try_recv().expect("the status");
        assert_eq!(entry.agent.map(|agent| agent.at), Some(5));

        state.reap_agents("elsewhere", |_| true);
        assert!(changes.try_recv().is_err(), "another host's agent stays");
        state.reap_agents("box", |pid| pid != 42);
        assert!(changes.try_recv().is_err(), "a live agent stays");
        state.reap_agents("box", |pid| pid == 42);
        let entry = changes.try_recv().expect("the status went");
        assert_eq!(entry.agent, None);
        state.reap_agents("box", |_| true);
        assert!(changes.try_recv().is_err(), "once");

        reported(
            Seen {
                agent: status(6),
                ..Seen::default()
            },
            &mut state,
        );
        let entry = changes.try_recv().expect("a new status");
        assert_eq!(entry.agent.map(|agent| agent.at), Some(6));
    }
}

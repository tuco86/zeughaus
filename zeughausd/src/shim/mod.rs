//! A terminal's shim: one PTY, its child and the kraxn recorder of its
//! output, in memory, as the terminal's user.
//!
//! `zeughausd shim --terminal <n> --connect <address>` asks the daemon at
//! `address` what to run (`/daemon/shim-spec`), starts it on a PTY, records
//! its output (masked first) and publishes the recording as kraxn session
//! `<n>` on a server without a listener. Its viewers, replicas and the
//! daemon's catalog reach it through exchanges it keeps parked at the
//! daemon (`Backend::Session(n)`); `/shim/close` ends the child.
//!
//! The history is bounded: without an archive the oldest rows past 100,000
//! are released, with one (a CI that copies the log) those past 1,000,000,
//! and before that whatever the archive acknowledged. When the child exits
//! its exit status becomes the log's `exit` annotation and the log ends. A
//! shim without an archive then serves the finished log until it is closed;
//! one with an archive exits once the archive holds the end, or a day after.
//!
//! A shim never exits because the daemon went away: weida dials the socket
//! again and the parked exchanges come back.

mod batch;
mod locale;
pub mod mask;
mod secrets;

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kraxn::{Dimensions, Input, LogId, MemStore, Options, Output, Recorder, Signal, SizePolicy};
use kraxn_weida::{Access, CATALOG_PATH, Event, REPLICATE_PATH, Server, Session, VIEW_PATH};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use weida::{Fingerprint, PeerIdentity, Runtime, RuntimeConfig, Trust};
use zeughaus_link::daemon::{
    DAEMON_SHIM_SPEC_PATH, EXIT_ANNOTATION, RunExit, ShimSpec, ShimSpecRequest,
    SizePolicy as Sizing,
};
use zeughaus_link::route::{self, Backend, Caller, Forward, Park, ROUTE_MAJOR, Refusal};
use zeughaus_route::Pending;

use crate::local::Daemon;
use batch::Batcher;
use mask::Masker;

/// The path a forward closes the terminal on.
pub const CLOSE_PATH: &str = "/shim/close";

/// Exchanges kept parked at the daemon.
const PARKED: usize = 4;

/// History rows kept without an archive.
const HISTORY_ROWS: u64 = 100_000;

/// History rows kept while an archive copies the log: an archive that falls
/// further behind loses the rows before.
const ARCHIVED_HISTORY_ROWS: u64 = 1_000_000;

/// How long a finished log waits for its archive to hold the end.
const ARCHIVE_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a closed terminal's child has after `SIGHUP`, before `SIGKILL`.
const HANG_UP_GRACE: Duration = Duration::from_secs(5);

/// How long the output of an exited child may still come: a grandchild that
/// holds the PTY open keeps its end from ever being read.
const EOF_WAIT: Duration = Duration::from_secs(1);

/// What one read of the PTY takes at most.
const READ_CHUNK: usize = 64 << 10;

/// The raw output a recorder keeps beyond its keyframes, in bytes.
const RAW_BYTES: u64 = 16 << 20;

const USAGE: &str = "usage: zeughausd shim --terminal <n> --connect <address>";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

/// `--terminal <n> --connect <address>`.
fn parse(args: &[String]) -> Result<(u64, String), String> {
    let (mut terminal, mut address) = (None, None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let value = rest.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--terminal" => {
                terminal = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--terminal {value:?} is no number"))?,
                )
            }
            "--connect" => address = Some(value.clone()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    match (terminal, address) {
        (Some(terminal), Some(address)) => Ok((terminal, address)),
        _ => Err("--terminal and --connect are required".to_owned()),
    }
}

/// Runs the shim; `args` follow `shim`.
pub fn main(args: &[String]) -> ExitCode {
    let (terminal, address) = match parse(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("[shim] {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // Windows ends no child with its parent: everything the shim starts is
    // in a job that ends with it, as a closed terminal's tree must.
    #[cfg(windows)]
    let _tree = crate::winjob::Job::kill_on_close()
        .and_then(|job| job.assign_self().map(|()| job))
        .map_err(|e| eprintln!("[shim {terminal}] the child's tree will outlive the shim: {e}"))
        .ok();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("zeughaus-shim")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[shim {terminal}] cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(terminal, &address)) {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, e)) => {
            eprintln!("[shim {terminal}] {e}");
            ExitCode::from(code)
        }
    }
}

async fn run(terminal: u64, address: &str) -> Result<(), (u8, String)> {
    let runtime = Runtime::new(RuntimeConfig::default())
        .map_err(|e| (2, format!("cannot start weida: {e}")))?;
    let daemon = Daemon::connect(&runtime, address)
        .await
        .map_err(|e| (2, e))?;
    let spec: ShimSpec = daemon
        .call(DAEMON_SHIM_SPEC_PATH, &ShimSpecRequest { terminal })
        .await
        .map_err(|e| (2, e))?;
    let child = spawn(&spec).map_err(|e| (1, e))?;
    let shim = Shim::new(&runtime, &spec).map_err(|e| (1, e))?;
    let parking = runtime.requester(Trust::by_address());
    let park_url = daemon.park_url();
    parking
        .connect(&park_url)
        .await
        .map_err(|e| (1, format!("cannot park at the daemon: {e}")))?;
    let (close_tx, close_rx) = mpsc::unbounded_channel();
    let _parked = {
        let server = Arc::clone(&shim.server);
        zeughaus_route::park(
            parking,
            park_url,
            Park {
                major: ROUTE_MAJOR,
                backend: Backend::Session(terminal),
            },
            PARKED,
            move |forward, pending| {
                tokio::spawn(serve(
                    Arc::clone(&server),
                    forward,
                    pending,
                    close_tx.clone(),
                ));
            },
        )
    };
    shim.run(child, close_rx).await;
    Ok(())
}

/// The child on its PTY.
struct Spawned {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

fn pty_size(dims: Dimensions) -> PtySize {
    // No pixel size: the viewers' cells differ, and a program that sizes
    // images by it would size them for none of them.
    PtySize {
        rows: dims.rows,
        cols: dims.cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Starts the spec's program on a PTY, with the locale, the environment,
/// the secret documents and the terminal's own variables.
fn spawn(spec: &ShimSpec) -> Result<Spawned, String> {
    let request = &spec.spawn;
    let dims = Dimensions {
        cols: request.cols.max(1),
        rows: request.rows.max(1),
    };
    let pair = native_pty_system()
        .openpty(pty_size(dims))
        .map_err(|e| format!("no PTY: {e}"))?;
    let mut command = if request.program.is_empty() {
        CommandBuilder::new_default_prog()
    } else {
        let mut command = CommandBuilder::new(&request.program);
        command.args(&request.args);
        command
    };
    let locale = locale::resolve();
    for (key, value, reason) in &locale.refused {
        eprintln!(
            "[shim] locale ({}): ignoring {key}={value} ({reason})",
            locale.source
        );
    }
    locale.apply_to(&mut command);
    // What every terminal announces about itself, before the request's own
    // environment so a request can still override them.
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    let mut env = request.env.clone();
    let documents = secrets::documents(&request.secrets);
    if !documents.is_empty() {
        match secrets::fetch(&documents) {
            Ok(fetched) => {
                let set = env.clone();
                secrets::merge(&mut env, &documents, &fetched, |name| {
                    set.iter().any(|(key, _)| key == name) || std::env::var_os(name).is_some()
                });
            }
            Err(e) => eprintln!("[shim] zeughaus secrets not merged: {e}"),
        }
    }
    for (key, value) in &env {
        command.env(key, value);
    }
    command.env("ZEUGHAUS_TERMINAL", spec.terminal.to_string());
    command.env("ZEUGHAUS_HOST", &spec.host);
    if let Some(runner) = &spec.ci_runner {
        command.env("ZEUGHAUS_RUNNER", runner);
    }
    let cwd = match &request.cwd {
        Some(cwd) => cwd.clone(),
        None => home_dir().unwrap_or_else(|| ".".to_owned()),
    };
    command.cwd(&cwd);
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("cannot start {:?}: {e}", request.program))?;
    // The child's EOF depends on nobody else holding the slave.
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("PTY reader: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("PTY writer: {e}"))?;
    Ok(Spawned {
        master: pair.master,
        child,
        reader,
        writer,
    })
}

fn home_dir() -> Option<String> {
    std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).ok()
}

fn user_name() -> String {
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

/// The recorder, its published session and what the spec decides.
struct Shim {
    recorder: Arc<Mutex<Recorder<MemStore>>>,
    server: Arc<Server>,
    session: Session,
    masker: Masker,
    /// The archive's key: its acknowledgements release history and end the
    /// shim.
    archive: Option<Fingerprint>,
    bound: u64,
    label: String,
}

impl Shim {
    fn new(runtime: &Runtime, spec: &ShimSpec) -> Result<Shim, String> {
        let request = &spec.spawn;
        let dims = Dimensions {
            cols: request.cols.max(1),
            rows: request.rows.max(1),
        };
        let now = now_micros();
        let mut options = Options::default();
        options.raw_rows = 1_000;
        options.raw_bytes = RAW_BYTES;
        let mut recorder =
            Recorder::create(MemStore::default(), LogId(spec.log), dims, now, options)
                .map_err(|e| format!("cannot record: {e}"))?;
        let kind = serde_json::to_value(request.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let command = std::iter::once(request.program.as_str())
            .chain(request.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let cwd = request.cwd.clone().or_else(home_dir).unwrap_or_default();
        let mut annotations = vec![
            ("zeughaus.label".to_owned(), request.label.clone()),
            ("zeughaus.kind".to_owned(), kind),
            ("command".to_owned(), command),
            ("cwd".to_owned(), cwd),
            ("host".to_owned(), spec.host.clone()),
            ("user".to_owned(), user_name()),
        ];
        annotations.extend(spec.annotations.clone());
        for (key, value) in &annotations {
            recorder
                .annotate(now, key, value)
                .map_err(|e| format!("cannot annotate {key}: {e}"))?;
        }
        let policy = match request.size {
            Sizing::Fixed => SizePolicy::Manual(dims),
            Sizing::Follow => SizePolicy::Latest,
        };
        let recorder = Arc::new(Mutex::new(recorder));
        let server = Arc::new(Server::detached(runtime, |_, _, _| None));
        let session = server.publish(&spec.terminal.to_string(), Arc::clone(&recorder), policy);
        let archive = match &request.archive {
            Some(fp) => Some(
                fp.parse::<Fingerprint>()
                    .map_err(|e| format!("archive {fp:?} is no fingerprint: {e}"))?,
            ),
            None => None,
        };
        Ok(Shim {
            recorder,
            server,
            session,
            masker: Masker::new(&request.masks),
            bound: if archive.is_some() {
                ARCHIVED_HISTORY_ROWS
            } else {
                HISTORY_ROWS
            },
            archive,
            label: request.label.clone(),
        })
    }

    /// Records `bytes` of output: masked, recorded, published, and the
    /// program's replies and signals handled.
    fn output(&mut self, bytes: &[u8], pty: &PtyWriter) {
        let masked = self.masker.push(bytes);
        self.record(&masked, pty);
    }

    fn record(&mut self, bytes: &[u8], pty: &PtyWriter) {
        if bytes.is_empty() {
            return;
        }
        let mut out = Output::default();
        let (from, rows) = {
            let mut recorder = lock(&self.recorder);
            let from = recorder.position();
            if let Err(e) = recorder.output(now_micros(), bytes, &mut out) {
                eprintln!("[shim] {}: output not recorded: {e}", self.label);
                return;
            }
            let (start, count) = (recorder.history_start(), recorder.row_count());
            if count - start > self.bound
                && let Err(e) = recorder.release(count - self.bound)
            {
                eprintln!("[shim] {}: history not released: {e}", self.label);
            }
            (from, recorder.history_start()..recorder.row_count())
        };
        self.session.output(from, &out, rows);
        pty.send(std::mem::take(&mut out.reply));
        for signal in out.signals.drain(..) {
            match signal {
                Signal::ClipboardRead { bytes } => self.session.clipboard_read(&bytes),
                Signal::ClipboardWrite { bytes } => self.session.clipboard_write(&bytes),
                Signal::Notification { title, body } => self.session.notify(&title, &body),
                _ => {}
            }
        }
    }

    /// Applies an event of the session's participants; answers whether the
    /// archive acknowledged the end of the log.
    fn event(&mut self, event: Event, pty: &PtyWriter, master: &dyn MasterPty) -> bool {
        let now = now_micros();
        match event {
            Event::Input(input) => {
                let mut bytes = Vec::new();
                {
                    let mut recorder = lock(&self.recorder);
                    if let Input::Focus(focused) = input
                        && let Err(e) = recorder.focus(now, focused)
                    {
                        eprintln!("[shim] {}: focus not recorded: {e}", self.label);
                    }
                    recorder.encode_input(&input, &mut bytes);
                }
                pty.send(bytes);
            }
            Event::Size(dims, info) => {
                {
                    let mut recorder = lock(&self.recorder);
                    if let Some(dims) = dims.filter(|&d| d != recorder.dims()) {
                        let _ = master.resize(pty_size(dims));
                        match recorder.resize(now, dims) {
                            Ok(()) => self.session.resized(dims),
                            Err(e) => eprintln!("[shim] {}: resize not recorded: {e}", self.label),
                        }
                    }
                    // A viewer whose cells are not known yet sends none.
                    if info.cell_width > 0 && info.cell_height > 0 {
                        let _ = recorder.set_terminal(now, info);
                    }
                }
                self.session.changed();
            }
            Event::Reply(bytes) => pty.send(bytes),
            Event::Replicated {
                peer, rows, ended, ..
            } => {
                let archive = self.archive.map(PeerIdentity::Key);
                if archive.is_some() && peer == archive {
                    if let Err(e) = lock(&self.recorder).release(rows) {
                        eprintln!("[shim] {}: history not released: {e}", self.label);
                    }
                    return ended;
                }
            }
            _ => {}
        }
        false
    }

    /// The child ended: what the masker held goes out, the exit status
    /// becomes the log's annotation, and the log ends.
    fn finish(&mut self, exit: RunExit, pty: &PtyWriter) {
        let tail = self.masker.flush();
        self.record(&tail, pty);
        let now = now_micros();
        {
            let mut recorder = lock(&self.recorder);
            if let Err(e) = recorder.annotate(now, EXIT_ANNOTATION, &exit.annotation()) {
                eprintln!("[shim] {}: exit not recorded: {e}", self.label);
            }
            if let Err(e) = recorder.finish(now) {
                eprintln!("[shim] {}: log not finished: {e}", self.label);
            }
        }
        self.session.changed();
    }

    async fn run(mut self, spawned: Spawned, mut close_rx: mpsc::UnboundedReceiver<()>) {
        let Spawned {
            master,
            mut child,
            mut reader,
            writer,
        } = spawned;
        let pid = child.process_id();
        let mut killer = child.clone_killer();
        let pty = PtyWriter::start(writer);
        let (output_tx, mut output_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        if output_tx.send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        });
        let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = exit_tx.send(status.ok().and_then(|s| {
                // A signal ends a unix child without a code of its own.
                s.signal().is_none().then(|| s.exit_code() as i32)
            }));
        });
        let mut killed = false;
        let mut exited: Option<Option<i32>> = None;
        let mut eof = false;
        let mut finished = false;
        // When the log ended without its archive holding it yet.
        let mut deadline: Option<tokio::time::Instant> = None;
        // Once the child's output has had its chance after the exit.
        let mut drained: Option<tokio::time::Instant> = None;
        let mut close_requested = false;
        let mut closable = true;
        let mut batcher = Batcher::new();
        loop {
            if eof && !batcher.is_empty() {
                let bytes = batcher.take(Instant::now());
                self.output(&bytes, &pty);
            }
            if let (Some(code), false) = (exited, finished)
                && (eof || drained.is_some_and(|at| tokio::time::Instant::now() >= at))
            {
                if !batcher.is_empty() {
                    let bytes = batcher.take(Instant::now());
                    self.output(&bytes, &pty);
                }
                self.finish(RunExit { code, killed }, &pty);
                finished = true;
                if close_requested {
                    if self.archive.is_none() {
                        return;
                    }
                    // A closed CI job still owes its archive the end.
                    deadline = Some(tokio::time::Instant::now() + Duration::from_secs(30));
                } else if self.archive.is_some() {
                    deadline = Some(tokio::time::Instant::now() + ARCHIVE_WAIT);
                }
            }
            let wake = match (finished, deadline, drained) {
                (true, Some(at), _) => at,
                (false, _, Some(at)) => at,
                _ => tokio::time::Instant::now() + Duration::from_secs(3600),
            };
            let due = batcher.due().map(tokio::time::Instant::from_std);
            tokio::select! {
                chunk = output_rx.recv(), if !eof => match chunk {
                    Some(bytes) => {
                        let now = Instant::now();
                        let mut batch = batcher.push(&bytes, now);
                        // What the reader queued meanwhile joins it.
                        while batch.is_none()
                            && let Ok(more) = output_rx.try_recv()
                        {
                            batch = batcher.push(&more, now);
                        }
                        if let Some(batch) = batch {
                            self.output(&batch, &pty);
                        }
                    }
                    None => eof = true,
                },
                () = tokio::time::sleep_until(due.unwrap_or(wake)), if due.is_some() => {
                    let bytes = batcher.take(Instant::now());
                    self.output(&bytes, &pty);
                }
                code = &mut exit_rx, if exited.is_none() => {
                    exited = Some(code.unwrap_or(None));
                    drained = Some(tokio::time::Instant::now() + EOF_WAIT);
                }
                event = self.session.event() => {
                    if let Some(event) = event
                        && self.event(event, &pty, master.as_ref())
                        && finished
                    {
                        return;
                    }
                }
                request = close_rx.recv(), if closable => {
                    if request.is_none() {
                        closable = false;
                        continue;
                    }
                    close_requested = true;
                    if finished {
                        if self.archive.is_none() {
                            return;
                        }
                        deadline = Some(tokio::time::Instant::now() + Duration::from_secs(30));
                        continue;
                    }
                    if exited.is_none() && !killed {
                        killed = true;
                        hang_up(pid, killer.as_mut());
                        let mut late = killer.clone_killer();
                        tokio::spawn(async move {
                            tokio::time::sleep(HANG_UP_GRACE).await;
                            kill(pid, late.as_mut());
                        });
                    }
                }
                () = tokio::time::sleep_until(wake) => {
                    if finished && deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
                        return;
                    }
                }
            }
        }
    }
}

/// Writes to the PTY from a thread of its own: a child that does not read
/// its input must not stop the shim.
struct PtyWriter {
    tx: std::sync::mpsc::Sender<Vec<u8>>,
}

impl PtyWriter {
    fn start(mut writer: Box<dyn Write + Send>) -> PtyWriter {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in rx {
                // A child that exited no longer reads; its input is dropped
                // as a local terminal's would be.
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
        });
        PtyWriter { tx }
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.tx.send(bytes);
        }
    }
}

/// Hangs up the process group the child leads: a non-interactive shell
/// keeps its children in its group, so a job's wrapper hears it too.
/// Without a pid, the child alone is ended.
fn hang_up(pid: Option<u32>, killer: &mut dyn ChildKiller) {
    signal_group(pid, killer, Stop::Hup);
}

/// Ends the process group the child led, whatever is left of it.
fn kill(pid: Option<u32>, killer: &mut dyn ChildKiller) {
    signal_group(pid, killer, Stop::Kill);
}

/// How a closed terminal's group is asked to end.
enum Stop {
    Hup,
    Kill,
}

#[cfg(unix)]
fn signal_group(pid: Option<u32>, killer: &mut dyn ChildKiller, stop: Stop) {
    match pid.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // `kill(0, ..)` would signal our own group, hence the guard.
        Some(pid) if pid > 0 => {
            let signal = match stop {
                Stop::Hup => libc::SIGHUP,
                Stop::Kill => libc::SIGKILL,
            };
            // SAFETY: a plain signal to the group the child leads; ESRCH only
            // means that group has already ended.
            unsafe { libc::kill(-pid, signal) };
        }
        _ => {
            let _ = killer.kill();
        }
    }
}

/// Windows has no process groups: the child is ended, and its tree goes with
/// the shim's job when the shim exits.
#[cfg(windows)]
fn signal_group(_pid: Option<u32>, killer: &mut dyn ChildKiller, _stop: Stop) {
    let _ = killer.kill();
}

/// The weida identity a forward's caller stands for, as the session's
/// acknowledgements compare it.
fn peer_of(caller: &Caller) -> Option<PeerIdentity> {
    let key = match caller {
        Caller::Key(key)
        | Caller::Ci {
            on_behalf: Some(key),
            ..
        } => key,
        Caller::Ci {
            ci,
            on_behalf: None,
        } => ci,
        Caller::Local { .. } => return None,
    };
    key.parse::<Fingerprint>().ok().map(PeerIdentity::Key)
}

fn access(access: route::Access) -> Access {
    match access {
        route::Access::View => Access::View,
        route::Access::Control => Access::Control,
    }
}

/// One forwarded exchange: a kraxn stream, or the close.
async fn serve(
    server: Arc<Server>,
    forward: Forward,
    pending: Pending,
    close: mpsc::UnboundedSender<()>,
) {
    match forward.path.as_str() {
        VIEW_PATH | CATALOG_PATH | REPLICATE_PATH => {
            let Ok(duplex) = pending.accept().await else {
                return;
            };
            server
                .serve_stream(
                    duplex.from,
                    duplex.to,
                    peer_of(&forward.caller),
                    access(forward.access),
                )
                .await;
        }
        CLOSE_PATH => {
            if forward.access != route::Access::Control {
                pending
                    .refuse(Refusal::Denied, "closing a terminal takes control")
                    .await;
                return;
            }
            let _ = close.send(());
            if let Ok(mut duplex) = pending.accept().await {
                let _ = duplex.to.shutdown().await;
            }
        }
        other => {
            pending
                .refuse(Refusal::UnknownPath, format!("a shim serves no {other}"))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_name_a_terminal_and_a_daemon() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse(&args(&[
                "--terminal",
                "7",
                "--connect",
                "weida+unix://%2Fs/"
            ])),
            Ok((7, "weida+unix://%2Fs/".to_owned()))
        );
        assert!(parse(&args(&["--terminal", "x", "--connect", "a"])).is_err());
        assert!(parse(&args(&["--terminal", "7"])).is_err());
        assert!(parse(&args(&["--wal", "f"])).is_err());
    }

    #[test]
    fn a_ci_stands_for_the_key_it_forwards_or_for_itself() {
        let a = format!("sha256:{}", "a".repeat(64));
        let b = format!("sha256:{}", "b".repeat(64));
        let key = |fp: &str| Some(PeerIdentity::Key(fp.parse().unwrap()));
        assert_eq!(peer_of(&Caller::Key(a.clone())), key(&a));
        assert_eq!(
            peer_of(&Caller::Ci {
                ci: a.clone(),
                on_behalf: Some(b.clone())
            }),
            key(&b)
        );
        assert_eq!(
            peer_of(&Caller::Ci {
                ci: a.clone(),
                on_behalf: None
            }),
            key(&a)
        );
        assert_eq!(
            peer_of(&Caller::Local {
                user: "hannes".to_owned()
            }),
            None
        );
    }
}

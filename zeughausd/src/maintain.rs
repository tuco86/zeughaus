//! Periodic maintenance of the host this runner lives on.
//!
//! `<state-dir>/maintain.toml` lists tasks, each an argv that runs every so
//! many minutes ([`zeughaus_link::maintain`]).
//!
//! One thread reads the file once a minute (a symlink into a dotfiles
//! checkout is fine, and an edit needs no restart), and runs a due task as a
//! run of the job host: a terminal in the `Triggered` group while it runs,
//! with a WAL under `<state-dir>/runs/<id>` that outlives it. Tasks run one
//! at a time, and only when this runner is idle: while one runs the host
//! counts as held, so CI prepares wait and graph jobs are refused, and a
//! toolchain update never swaps files under a build.
//!
//! `<state-dir>/maintain/<name>.json` records the last start of each task;
//! it is what makes a task due again, and what `zeughaus-runner maintain`
//! prints. A failed task sends an [`Alert`], which the runner publishes to
//! every editor.
//!
//! A task sees `ZEUGHAUS_MAINTAIN` (its name) and `ZEUGHAUS_STATE_DIR` (this
//! runner's state directory), so a `zeughaus-runner tidy` task works on the
//! runner's own state.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zeughaus_job::{JobSpec, ProcessHost, RunHandle, RunKind};
use zeughaus_link::files;
use zeughaus_link::maintain::{Outcome, State, Task, load, load_state, state_path};

use crate::jobs::JobHost;

/// The wait before the first look, so that a runner that has just started or
/// restarted is serving before it begins a task.
const FIRST_LOOK: Duration = Duration::from_secs(30);

/// The time between two looks at the file.
const INTERVAL: Duration = Duration::from_secs(60);

/// What a failed task asks the runner to tell the editors.
pub struct Alert {
    pub title: String,
    pub body: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether a task last started as `state` says is due at `now`.
fn due(state: Option<&State>, every_minutes: u32, now: u64) -> bool {
    state.is_none_or(|s| now >= s.started.saturating_add(u64::from(every_minutes) * 60))
}

/// Starts the maintenance thread. `exe` is this binary: the tasks run under
/// its `timeout` subcommand, which macOS and Windows have no equivalent of.
/// Failures leave through `alerts`; the runner's loop publishes them.
pub fn start(host: Arc<JobHost>, state_dir: PathBuf, exe: PathBuf, alerts: Sender<Alert>) {
    let spawned = std::thread::Builder::new()
        .name("zeughaus-maintain".to_owned())
        .spawn(move || {
            std::thread::sleep(FIRST_LOOK);
            // The last file error logged: it is read every minute, and a
            // broken file says so once.
            let mut logged = None;
            loop {
                tick(&host, &state_dir, &exe, &alerts, &mut logged);
                std::thread::sleep(INTERVAL);
            }
        });
    if let Err(e) = spawned {
        eprintln!("[maintain] cannot start the maintenance thread: {e}");
    }
}

fn tick(
    host: &JobHost,
    state_dir: &Path,
    exe: &Path,
    alerts: &Sender<Alert>,
    logged: &mut Option<String>,
) {
    let tasks = match load(state_dir) {
        Ok(Some(tasks)) => {
            *logged = None;
            tasks
        }
        Ok(None) => return,
        Err(e) => {
            if logged.as_deref() != Some(e.as_str()) {
                eprintln!("[maintain] {e}");
                *logged = Some(e);
            }
            return;
        }
    };
    for task in &tasks {
        let state = load_state(state_dir, &task.name);
        if !due(state.as_ref(), task.every_minutes, now()) {
            continue;
        }
        // Not now: a held runner is draining or paused by hand, and a live
        // run is somebody's build. The task stays due for the next look.
        if host.held() || host.live_runs() != 0 {
            return;
        }
        run_task(host, state_dir, exe, task, alerts);
    }
}

fn run_task(host: &JobHost, state_dir: &Path, exe: &Path, task: &Task, alerts: &Sender<Alert>) {
    let path = state_path(state_dir, &task.name);
    let mut state = State {
        started: now(),
        finished: None,
        code: None,
        killed: false,
        run: None,
    };
    host.set_maintaining(true);
    let outcome = match start_run(host, state_dir, exe, task, &mut state, &path) {
        Ok(handle) => {
            let exit = handle.wait();
            state.code = exit.code;
            state.killed = exit.killed;
            Outcome::of(exit.code, exit.killed)
        }
        Err(e) => {
            eprintln!("[maintain] {}: cannot start: {e}", task.name);
            Outcome::NoCode
        }
    };
    host.set_maintaining(false);
    state.finished = Some(now());
    if let Err(e) = files::write_json(&path, &state) {
        eprintln!("[maintain] {}: {e}", task.name);
    }
    if outcome == Outcome::Ok {
        eprintln!("[maintain] {}: ok", task.name);
        return;
    }
    let log = state
        .run
        .as_deref()
        .map(|run| format!("; log {}", Path::new(run).join("wal").display()))
        .unwrap_or_default();
    let line = format!("{}{log}", outcome.reason());
    eprintln!("[maintain] {}: {line}", task.name);
    let alert = Alert {
        title: format!("maintenance failed: {}", task.name),
        body: format!("{}: {line}", hostname()),
    };
    if alerts.send(alert).is_err() {
        eprintln!("[maintain] {}: nobody to alert", task.name);
    }
}

/// Records the start and spawns the task. `state.run` is set before the
/// record is written, so a runner that dies mid-task leaves the log's place.
fn start_run(
    host: &JobHost,
    state_dir: &Path,
    exe: &Path,
    task: &Task,
    state: &mut State,
    path: &Path,
) -> Result<Box<dyn RunHandle>, String> {
    let run_dir = host.new_run_dir()?;
    state.run = Some(run_dir.to_string_lossy().into_owned());
    files::write_json(path, &*state)?;
    let mut args = vec![
        "timeout".to_owned(),
        (u64::from(task.timeout_minutes) * 60).to_string(),
        "--".to_owned(),
    ];
    args.extend(task.command.iter().cloned());
    host.spawn(JobSpec {
        label: format!("maintain {}", task.name),
        program: exe.to_string_lossy().into_owned(),
        args,
        env: vec![
            ("ZEUGHAUS_MAINTAIN".to_owned(), task.name.clone()),
            (
                "ZEUGHAUS_STATE_DIR".to_owned(),
                state_dir.to_string_lossy().into_owned(),
            ),
        ],
        cwd: home(),
        run_dir,
        started: state.started,
        artifacts: Vec::new(),
        kind: RunKind::Maintenance,
    })
}

fn home() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|key| std::env::var_os(key).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown host".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(started: u64) -> State {
        State {
            started,
            finished: Some(started + 5),
            code: Some(0),
            killed: false,
            run: Some("/runs/7".to_owned()),
        }
    }

    #[test]
    fn a_task_is_due_by_its_last_start() {
        let every = 10;
        // Never run.
        assert!(due(None, every, 1_000_000));
        // The next start is still ahead.
        assert!(!due(Some(&state(1_000_000)), every, 1_000_000 + 599));
        // Exactly at, and past, the period.
        assert!(due(Some(&state(1_000_000)), every, 1_000_000 + 600));
        assert!(due(Some(&state(1_000_000)), every, 1_000_000 + 5_000));
    }
}

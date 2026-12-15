//! `<state-dir>/maintain.toml` and the records of its tasks: the worker runs
//! the tasks and writes the records, `zh maintenance list` reads both.
//!
//! The file lists tasks, each an argv that runs every so many minutes:
//!
//! ```toml
//! [[task]]
//! name = "rust"
//! command = ["rustup", "update"]
//! every_minutes = 60
//! timeout_minutes = 30     # the default
//! ```
//!
//! `<state-dir>/maintain/<name>.json` records the last start of each task.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files;
use crate::names::valid_name;

/// `<state-dir>/maintain.toml`.
pub const CONFIG_FILE: &str = "maintain.toml";

/// `<state-dir>/maintain/`: one record per task.
const STATE_DIR: &str = "maintain";

/// What `timeout` answers when its deadline ended the run.
const TIMED_OUT: i32 = 124;

/// A week: the longest period a task may have.
const MAX_EVERY_MINUTES: u32 = 10_080;

/// A day: the longest deadline a task may have.
const MAX_TIMEOUT_MINUTES: u32 = 1_440;

fn thirty() -> u32 {
    30
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintainFile {
    #[serde(default)]
    task: Vec<Task>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// A file name under `maintain/` and the label of the run's terminal.
    pub name: String,
    /// The program and its arguments. No shell: a task that needs one says
    /// so in its argv.
    pub command: Vec<String>,
    pub every_minutes: u32,
    #[serde(default = "thirty")]
    pub timeout_minutes: u32,
}

/// The last start of a task. Written when it starts and again when it ends,
/// so a record without `finished` is a task that is running, or that was cut
/// short with the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Unix seconds.
    pub started: u64,
    #[serde(default)]
    pub finished: Option<u64>,
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub killed: bool,
    /// The run directory holding the task's exit record; `None` when the task never
    /// started.
    #[serde(default)]
    pub run: Option<String>,
    /// The terminal holding the run's log. The task's next run closes it, so
    /// a task keeps the log of its last run and no more.
    #[serde(default)]
    pub terminal: Option<u64>,
}

/// How a finished task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Exit(i32),
    TimedOut,
    Killed,
    /// A signal ended it, or it never started.
    NoCode,
}

impl Outcome {
    pub fn of(code: Option<i32>, killed: bool) -> Outcome {
        match (code, killed) {
            (_, true) => Outcome::Killed,
            (Some(0), false) => Outcome::Ok,
            (Some(TIMED_OUT), false) => Outcome::TimedOut,
            (Some(n), false) => Outcome::Exit(n),
            (None, false) => Outcome::NoCode,
        }
    }

    /// The word of a log line and an alert.
    pub fn reason(self) -> String {
        match self {
            Outcome::Ok => "ok".to_owned(),
            Outcome::Exit(n) => format!("exited {n}"),
            Outcome::TimedOut => "timed out".to_owned(),
            Outcome::Killed => "killed".to_owned(),
            Outcome::NoCode => "ended without an exit code".to_owned(),
        }
    }

    /// The column of `zh maintenance list`.
    pub fn label(self) -> String {
        match self {
            Outcome::Exit(n) => format!("exit {n}"),
            Outcome::NoCode => "no exit code".to_owned(),
            other => other.reason(),
        }
    }
}

impl State {
    /// How the task ended; `None` while it runs.
    pub fn outcome(&self) -> Option<Outcome> {
        self.finished?;
        Some(Outcome::of(self.code, self.killed))
    }
}

fn parse(text: &str) -> Result<Vec<Task>, String> {
    let file: MaintainFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    for task in &file.task {
        if !valid_name(&task.name) {
            return Err(format!(
                "task name `{}` must match [a-z0-9][a-z0-9-]*",
                task.name
            ));
        }
        if !seen.insert(task.name.as_str()) {
            return Err(format!("task `{}` is listed twice", task.name));
        }
        if task
            .command
            .first()
            .is_none_or(|program| program.is_empty())
        {
            return Err(format!("task `{}`: command is empty", task.name));
        }
        if !(1..=MAX_EVERY_MINUTES).contains(&task.every_minutes) {
            return Err(format!(
                "task `{}`: every_minutes must be 1..={MAX_EVERY_MINUTES}",
                task.name
            ));
        }
        if !(1..=MAX_TIMEOUT_MINUTES).contains(&task.timeout_minutes) {
            return Err(format!(
                "task `{}`: timeout_minutes must be 1..={MAX_TIMEOUT_MINUTES}",
                task.name
            ));
        }
    }
    Ok(file.task)
}

/// `Ok(None)` when there is no `maintain.toml`: this host has nothing to
/// maintain. An error names the file.
pub fn load(state_dir: &Path) -> Result<Option<Vec<Task>>, String> {
    let path = state_dir.join(CONFIG_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse(&text)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The record of task `name`.
pub fn state_path(state_dir: &Path, name: &str) -> PathBuf {
    state_dir.join(STATE_DIR).join(format!("{name}.json"))
}

/// The record of `name`. An unreadable one is reported and counts as none:
/// the task runs again, which rewrites it.
pub fn load_state(state_dir: &Path, name: &str) -> Option<State> {
    let path = state_path(state_dir, name);
    if !path.exists() {
        return None;
    }
    match files::read_json(&path) {
        Ok(state) => Some(state),
        Err(e) => {
            eprintln!("[maintain] {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_has_a_default_deadline() {
        let tasks = parse(
            "[[task]]\nname = \"rust\"\ncommand = [\"rustup\", \"update\"]\nevery_minutes = 60\n",
        )
        .unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].timeout_minutes, 30);
    }

    #[test]
    fn an_empty_command_is_refused() {
        let err =
            parse("[[task]]\nname = \"rust\"\ncommand = []\nevery_minutes = 60\n").unwrap_err();
        assert!(err.contains("command is empty"), "{err}");
    }

    #[test]
    fn a_duplicate_name_is_refused() {
        let text = "[[task]]\nname = \"rust\"\ncommand = [\"a\"]\nevery_minutes = 60\n\
                    [[task]]\nname = \"rust\"\ncommand = [\"b\"]\nevery_minutes = 60\n";
        let err = parse(text).unwrap_err();
        assert!(err.contains("listed twice"), "{err}");
    }

    #[test]
    fn names_and_periods_are_bounded() {
        let bad_name = "[[task]]\nname = \"../x\"\ncommand = [\"a\"]\nevery_minutes = 1\n";
        assert!(parse(bad_name).is_err());
        let no_period = "[[task]]\nname = \"x\"\ncommand = [\"a\"]\nevery_minutes = 0\n";
        assert!(parse(no_period).is_err());
        let long_deadline = "[[task]]\nname = \"x\"\ncommand = [\"a\"]\nevery_minutes = 1\ntimeout_minutes = 1441\n";
        assert!(parse(long_deadline).is_err());
        assert!(
            parse("[[task]]\nname = \"x\"\ncommand = [\"a\"]\nevery_minutes = 1\nbogus = 1\n")
                .is_err()
        );
        assert_eq!(parse("").unwrap(), Vec::new());
    }

    #[test]
    fn outcomes_are_told_apart() {
        assert_eq!(Outcome::of(Some(0), false), Outcome::Ok);
        assert_eq!(Outcome::of(Some(3), false), Outcome::Exit(3));
        assert_eq!(Outcome::of(Some(124), false), Outcome::TimedOut);
        assert_eq!(Outcome::of(None, true), Outcome::Killed);
        assert_eq!(Outcome::of(None, false), Outcome::NoCode);
        assert_eq!(Outcome::Exit(3).reason(), "exited 3");
        assert_eq!(Outcome::Exit(3).label(), "exit 3");
    }
}

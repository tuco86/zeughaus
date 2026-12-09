//! Agent sessions the CI asks this worker to open, each in a terminal of the
//! host's daemon, and what this worker tells the CI about them.
//!
//! `<state-dir>/sessions.json` records each session the CI started here with
//! its terminal, so a restarted worker still reports and watches it: the
//! terminal outlives the worker in its shim. A watcher per session reports
//! its end as `SessionEnded` and drops the record; an end that could not be
//! sent while the CI was unreachable stays recorded and goes out with the
//! next `Hello`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeughaus_link::enlist::{FromRunner, SessionReport, SessionSpec};

use super::{Executor, lock};

/// What opens, closes and waits for a session's terminal: the worker's
/// agents.
pub trait SessionHost: Send + Sync {
    /// The terminal the session runs in.
    fn open(&self, spec: &SessionSpec) -> Result<u64, String>;
    fn close(&self, terminal: u64) -> Result<(), String>;
    /// Waits until the terminal's child ended: `(code, killed)`.
    fn wait(&self, terminal: u64) -> (Option<i32>, bool);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: u64,
    terminal: u64,
    /// `(code, killed)` once it ended and the CI was not told yet.
    #[serde(default)]
    end: Option<(Option<i32>, bool)>,
    /// The repository and ticket of a master session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master: Option<(String, u64)>,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("sessions.json")
}

fn load(state_dir: &Path) -> Vec<Record> {
    std::fs::read(path(state_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn store(state_dir: &Path, records: &[Record]) {
    if let Err(e) = zeughaus_link::files::write_json(&path(state_dir), &records) {
        eprintln!("[enlist] sessions: {e}");
    }
}

impl Executor {
    /// Changes the records under the sessions lock.
    fn change_sessions<T>(&self, change: impl FnOnce(&mut Vec<Record>) -> T) -> T {
        let _held = lock(&self.sessions_lock);
        let mut records = load(&self.state_dir);
        let answer = change(&mut records);
        store(&self.state_dir, &records);
        answer
    }

    /// Opens session `spec` on a thread of its own and answers the CI.
    pub(super) fn open_session(self: &Arc<Self>, spec: SessionSpec) {
        let exec = Arc::clone(self);
        std::thread::spawn(move || {
            let id = spec.id;
            let Some(host) = exec.agents.clone() else {
                exec.send(FromRunner::SessionFailed {
                    id,
                    message: "this worker hosts no agent sessions".to_owned(),
                });
                return;
            };
            match host.open(&spec) {
                Ok(terminal) => {
                    eprintln!("[enlist] session {id} in terminal {terminal}");
                    let master = spec
                        .doc
                        .filter(|_| spec.kind == zeughaus_link::SessionKind::Master)
                        .map(|n| (spec.repo.clone(), n));
                    exec.change_sessions(|records| {
                        records.retain(|r| r.id != id);
                        records.push(Record {
                            id,
                            terminal,
                            end: None,
                            master: master.clone(),
                        });
                    });
                    exec.send(FromRunner::SessionOpened { id, terminal });
                    exec.watch_session(id, terminal, master);
                }
                Err(message) => {
                    eprintln!("[enlist] session {id} refused: {message}");
                    exec.send(FromRunner::SessionFailed { id, message });
                }
            }
        });
    }

    /// Ends session `id`'s terminal; its watcher reports the end.
    pub(super) fn close_session(&self, id: u64) {
        let record = {
            let _held = lock(&self.sessions_lock);
            load(&self.state_dir).into_iter().find(|r| r.id == id)
        };
        let (Some(record), Some(host)) = (record, self.agents.as_ref()) else {
            eprintln!("[enlist] no session {id} to close");
            return;
        };
        if let Err(e) = host.close(record.terminal) {
            eprintln!("[enlist] cannot close session {id}: {e}");
        }
    }

    /// Watches the terminal of session `id` on this thread until it ends;
    /// the end of a master (`master`: its repository and ticket) carries
    /// its last words.
    fn watch_session(self: &Arc<Self>, id: u64, terminal: u64, master: Option<(String, u64)>) {
        let Some(host) = self.agents.clone() else {
            return;
        };
        let end = host.wait(terminal);
        eprintln!("[enlist] session {id} ended");
        let report = master
            .as_ref()
            .and_then(|(repo, n)| crate::agents::transcript_report(&self.state_dir, repo, *n));
        let sent = self.send(FromRunner::SessionEnded {
            id,
            code: end.0,
            killed: end.1,
            report,
        });
        self.change_sessions(|records| {
            if sent {
                records.retain(|r| r.id != id);
            } else if let Some(record) = records.iter_mut().find(|r| r.id == id) {
                record.end = Some(end);
            }
        });
    }

    /// Watches the sessions a previous process recorded and did not see end.
    pub(super) fn recover_sessions(self: &Arc<Self>) {
        if self.agents.is_none() {
            return;
        }
        for record in load(&self.state_dir) {
            if record.end.is_none() {
                let exec = Arc::clone(self);
                std::thread::spawn(move || {
                    exec.watch_session(record.id, record.terminal, record.master)
                });
            }
        }
    }

    /// The sessions this runner holds, for `Hello`; an ended master's
    /// carries its last words.
    pub(super) fn session_reports(&self) -> Vec<SessionReport> {
        let records = {
            let _held = lock(&self.sessions_lock);
            load(&self.state_dir)
        };
        records
            .into_iter()
            .map(|r| SessionReport {
                id: r.id,
                terminal: r.terminal,
                end: r.end,
                report: r.end.and(r.master.as_ref()).and_then(|(repo, n)| {
                    crate::agents::transcript_report(&self.state_dir, repo, *n)
                }),
            })
            .collect()
    }

    /// After a welcome: the ends `Hello` carried are told.
    pub(super) fn sessions_reported(&self) {
        self.change_sessions(|records| records.retain(|r| r.end.is_none()));
    }
}

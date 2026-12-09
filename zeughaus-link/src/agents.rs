//! The clones agent sessions work in, and the user's work checkouts: where
//! they live, and whether a master may start in its clone. The worker asks
//! before it opens a master's terminal, so the CI sees a refusal at once;
//! `zeughaus-cli master` asks again before every start of omp.
//!
//! The sessions' clones live in the state directory, never among the user's
//! own checkouts: `<state-dir>/agent-work/{master,plan}/<host>/<owner>/<repo>`.
//! A work checkout is `<work root>/<host>/<owner>/<repo>`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The directory checkouts live under: `$ZEUGHAUS_WORK`, else `~/work`.
#[cfg(unix)]
pub fn work_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("ZEUGHAUS_WORK").filter(|root| !root.is_empty()) {
        return Some(PathBuf::from(root));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join("work"))
}

/// The checkout of `origin` (`host/owner/name`, as `normalize_origin` gives
/// it) under `root`. The origin comes from a peer, so it must be a relative
/// path of at least three plain segments.
pub fn checkout_of(root: &Path, origin: &str) -> Result<PathBuf, String> {
    let refused = || format!("{origin:?} names no checkout under the work root");
    if origin.is_empty()
        || origin.starts_with('/')
        || !origin.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'.' | b'_' | b':' | b'/' | b'-')
        })
        || (cfg!(windows) && origin.contains(':'))
    {
        return Err(refused());
    }
    let segments: Vec<&str> = origin.split('/').collect();
    if segments.len() < 3
        || segments
            .iter()
            .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(refused());
    }
    Ok(root.join(origin))
}

/// The directory the agent sessions' clones live under.
pub fn agent_root(state_dir: &Path) -> PathBuf {
    state_dir.join("agent-work")
}

/// The clone the master session executes the plans of `origin` in.
pub fn master_dir(state_dir: &Path, origin: &str) -> Result<PathBuf, String> {
    checkout_of(&agent_root(state_dir).join("master"), origin)
}

/// The clone plans of `origin` are made in; it borrows the master clone's
/// objects.
pub fn plan_clone_dir(state_dir: &Path, origin: &str) -> Result<PathBuf, String> {
    checkout_of(&agent_root(state_dir).join("plan"), origin)
}

/// The file in the master clone's `.git/` that names the ticket whose
/// master last started omp there. Its content is the ticket number and a
/// newline.
pub const MASTER_RECORD: &str = "zeughaus-master";

/// The omp session directory (`--session-dir`) of ticket `number`'s
/// masters.
pub fn master_sessions(state_dir: &Path, repo: &str, number: u64) -> PathBuf {
    state_dir
        .join("agents")
        .join(repo)
        .join(format!("master-{number}"))
}

/// What the master clone holds that `origin/<branch>` does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Holds {
    changed: usize,
    ahead: u64,
}

impl Holds {
    pub fn is_empty(self) -> bool {
        self.changed == 0 && self.ahead == 0
    }

    /// `3 changed files and 1 unpushed commit`, `1 changed file`, `2
    /// unpushed commits`, `no changes`.
    pub fn text(self) -> String {
        let plural =
            |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if self.changed > 0 {
            parts.push(plural(self.changed as u64, "changed file", "changed files"));
        }
        if self.ahead > 0 {
            parts.push(plural(self.ahead, "unpushed commit", "unpushed commits"));
        }
        if parts.is_empty() {
            "no changes".to_owned()
        } else {
            parts.join(" and ")
        }
    }
}

/// Why a master cannot start in its clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The clone holds work no master recorded.
    Unrecorded,
    /// The clone holds work of another ticket.
    Other(u64),
    /// The clone holds work of this ticket, but its omp session is gone.
    SessionGone,
}

/// How a master starts omp in its clone.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Fresh,
    Resume(PathBuf),
    Refuse(Refusal),
}

/// How the master of `ticket` starts in a clone that holds `holds`, whose
/// record names `recorded`, with `earlier` the newest omp session of the
/// ticket's masters. A ticket with a session resumes it, also in a clean
/// clone; work in the clone is only ever resumed by its own ticket.
fn start_of(holds: Holds, recorded: Option<u64>, ticket: u64, earlier: Option<PathBuf>) -> Start {
    if holds.is_empty() {
        return earlier.map_or(Start::Fresh, Start::Resume);
    }
    match recorded {
        None => Start::Refuse(Refusal::Unrecorded),
        Some(m) if m != ticket => Start::Refuse(Refusal::Other(m)),
        Some(_) => earlier.map_or(Start::Refuse(Refusal::SessionGone), Start::Resume),
    }
}

/// Why the master cannot start in `root`, for the session's failure, the
/// ticket's note and the notice; `age` is the seconds since the newest
/// change in the clone.
fn refusal_text(
    root: &Path,
    sessions: &Path,
    refusal: Refusal,
    holds: Holds,
    age: Option<u64>,
) -> String {
    let held = format!("{} holds {}", root.display(), holds.text());
    let changed = age
        .map(|age| format!(", last changed {} ago", crate::ci::age(age)))
        .unwrap_or_default();
    match refusal {
        Refusal::Unrecorded => format!(
            "{held}, which no master recorded{changed}; commit and push, or stash them, to start"
        ),
        Refusal::Other(m) => format!(
            "{held} of ticket #{m}{changed}; Requeue #{m} to resume it there, or commit and \
             push, or stash them"
        ),
        Refusal::SessionGone => format!(
            "{held} of this ticket{changed}, but no omp session is left under {}; commit and \
             push, or stash them",
            sessions.display()
        ),
    }
}

/// Runs git in `dir`; `Err` is its last line of stderr. It never asks for
/// credentials: nobody would answer.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("git failed")
        .trim()
        .to_owned())
}

/// What the master clone holds that `origin/<branch>` does not, and the
/// seconds since its newest changed file was modified.
fn probe(root: &Path, branch: &str) -> Result<(Holds, Option<u64>), String> {
    let inspect = |e: String| format!("cannot inspect {}: {e}", root.display());
    let status = git(root, &["status", "--porcelain"]).map_err(inspect)?;
    let lines: Vec<&str> = status.lines().filter(|line| !line.is_empty()).collect();
    let now = std::time::SystemTime::now();
    let age = lines
        .iter()
        .filter_map(|line| line.get(3..))
        .map(|path| path.split_once(" -> ").map_or(path, |(_, to)| to))
        .filter(|path| !path.starts_with('"'))
        .filter_map(|path| {
            std::fs::symlink_metadata(root.join(path))
                .ok()?
                .modified()
                .ok()
        })
        .max()
        .and_then(|newest| now.duration_since(newest).ok())
        .map(|age| age.as_secs());
    let range = format!("origin/{branch}..HEAD");
    let counted = git(root, &["rev-list", "--count", &range]).map_err(inspect)?;
    let ahead = counted
        .trim()
        .parse()
        .map_err(|_| inspect(format!("git rev-list --count {range} answered {counted:?}")))?;
    Ok((
        Holds {
            changed: lines.len(),
            ahead,
        },
        age,
    ))
}

/// The ticket whose master last started omp in the clone, if it says.
fn recorded_ticket(root: &Path) -> Option<u64> {
    std::fs::read_to_string(root.join(".git").join(MASTER_RECORD))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The newest non-empty omp session file directly in `dir`.
pub fn earlier_session(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            (meta.is_file() && meta.len() > 0).then_some((meta.modified().ok()?, entry.path()))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// How the master of `ticket` starts in `root`; `Ok` is `Fresh` or
/// `Resume`, a refusal is `Err` with its reason.
pub fn master_start(
    root: &Path,
    branch: &str,
    ticket: u64,
    sessions: &Path,
) -> Result<(Start, Holds), String> {
    let (holds, age) = probe(root, branch)?;
    match start_of(
        holds,
        recorded_ticket(root),
        ticket,
        earlier_session(sessions),
    ) {
        Start::Refuse(refusal) => Err(refusal_text(root, sessions, refusal, holds, age)),
        start => Ok((start, holds)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn an_origin_names_a_checkout_three_levels_down() {
        let root = Path::new("/home/u/work");
        assert_eq!(
            checkout_of(root, "git.doodleshnookie.net/tuco86/zeughaus"),
            Ok(PathBuf::from(
                "/home/u/work/git.doodleshnookie.net/tuco86/zeughaus"
            ))
        );
        assert_eq!(
            checkout_of(root, "git.example.org:2222/o/r"),
            Ok(PathBuf::from("/home/u/work/git.example.org:2222/o/r"))
        );
        for bad in [
            "",
            "/etc/x/y",
            "host/repo",
            "host/../x/y",
            "host/./x",
            "host//x/y",
            "host/o/r/",
            "Host/o/r",
            "host/o/r x",
        ] {
            assert!(checkout_of(root, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn agent_clones_live_in_the_state_directory() {
        let state = Path::new("/s");
        assert_eq!(
            master_dir(state, "h/o/r"),
            Ok(PathBuf::from("/s/agent-work/master/h/o/r"))
        );
        assert_eq!(
            plan_clone_dir(state, "h/o/r"),
            Ok(PathBuf::from("/s/agent-work/plan/h/o/r"))
        );
        assert!(master_dir(state, "host/../x/y").is_err());
        assert!(plan_clone_dir(state, "host/../x/y").is_err());
    }

    #[test]
    fn a_master_resumes_its_own_session_and_refuses_work_of_others() {
        let f = PathBuf::from("/s/a.jsonl");
        let clean = Holds::default();
        let dirty = Holds {
            changed: 2,
            ahead: 0,
        };
        let ahead = Holds {
            changed: 0,
            ahead: 1,
        };
        let rows = [
            (clean, None, None, Start::Fresh),
            (clean, None, Some(f.clone()), Start::Resume(f.clone())),
            (dirty, Some(44), Some(f.clone()), Start::Resume(f.clone())),
            (ahead, Some(44), Some(f.clone()), Start::Resume(f.clone())),
            (dirty, Some(44), None, Start::Refuse(Refusal::SessionGone)),
            (
                dirty,
                Some(50),
                Some(f.clone()),
                Start::Refuse(Refusal::Other(50)),
            ),
            (
                dirty,
                None,
                Some(f.clone()),
                Start::Refuse(Refusal::Unrecorded),
            ),
        ];
        for (holds, recorded, earlier, expected) in rows {
            let row = format!("{holds:?} {recorded:?} {earlier:?}");
            assert_eq!(start_of(holds, recorded, 44, earlier), expected, "{row}");
        }
    }
}

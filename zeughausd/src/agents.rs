//! Agent sessions the CI opens on this worker, each in a terminal of the
//! worker's mux, and the work shell of a project. Both run `zeughaus-cli`
//! (`plan`, `master`, `work`), which does the session's work; this side
//! opens the terminal, refuses a master its clone cannot take before the
//! terminal opens, and reads the last words of a master that ended.

use std::path::{Path, PathBuf};

use zeughaus_link::SessionKind;
use zeughaus_link::agents::{
    agent_root, earlier_session, master_dir, master_sessions, master_start, plan_clone_dir,
};
#[cfg(unix)]
use zeughaus_link::agents::{checkout_of, work_root};
use zeughaus_link::enlist::SessionSpec;
use zeughaus_link::names::valid_name;
use zeughaus_mux::{Dimensions, TerminalId};
use zeughaus_terminal::Profile;
use zeughaus_terminal::wal::Wal;

use crate::enlist::SessionHost;
use crate::mux::{MuxService, OwnedPlacement};

/// The `zeughaus-cli` beside `exe`, this process's binary, else the one on
/// `PATH`. Looked for at every start, so one installed beside the daemon
/// later is found.
pub fn cli_program(exe: &Path) -> PathBuf {
    let beside = exe.with_file_name(format!("zeughaus-cli{}", std::env::consts::EXE_SUFFIX));
    if beside.is_file() {
        beside
    } else {
        PathBuf::from("zeughaus-cli")
    }
}

/// Opens agent sessions in the worker's mux.
pub struct Agents {
    mux: MuxService,
    state_dir: PathBuf,
    exe: PathBuf,
}

impl Agents {
    pub fn new(mux: MuxService, state_dir: PathBuf, exe: PathBuf) -> Agents {
        Agents {
            mux,
            state_dir,
            exe,
        }
    }
}

/// `ZEUGHAUS_MACHINES`: `name=ssh` for each machine with an ssh
/// destination, `;`-separated.
fn machines_env(spec: &SessionSpec) -> String {
    spec.machines
        .iter()
        .filter_map(|m| Some(format!("{}={}", m.name, m.ssh.as_deref()?)))
        .collect::<Vec<_>>()
        .join(";")
}

impl SessionHost for Agents {
    fn open(&self, spec: &SessionSpec) -> Result<u64, String> {
        if !valid_name(&spec.repo) {
            return Err(format!("{:?} is no repository name", spec.repo));
        }
        let master = master_dir(&self.state_dir, &spec.origin)?;
        let dir = match spec.kind {
            SessionKind::Master => master.clone(),
            SessionKind::Plan => plan_clone_dir(&self.state_dir, &spec.origin)?,
        };
        for clone in [&master, &dir] {
            if clone.exists() && !clone.is_dir() {
                return Err(format!("{} exists and is no checkout", clone.display()));
            }
        }
        let (word, label) = match (spec.kind, spec.doc) {
            (SessionKind::Plan, Some(n)) => ("plan", format!("plan {} #{n}", spec.repo)),
            (SessionKind::Plan, None) => ("plan", format!("plan {}", spec.repo)),
            (SessionKind::Master, Some(n)) => ("master", format!("master {} #{n}", spec.repo)),
            (SessionKind::Master, None) => {
                return Err("a master session needs its ticket".to_owned());
            }
        };
        // A master that cannot use its clone is refused here, before a
        // terminal opens, so the CI sees why at once. A missing clone is
        // cloned by the session, which then starts fresh.
        if let (SessionKind::Master, Some(n)) = (spec.kind, spec.doc)
            && master.is_dir()
        {
            let sessions = master_sessions(&self.state_dir, &spec.repo, n);
            master_start(&master, &spec.default_branch, n, &sessions)?;
        }
        // A missing clone is made by the session itself, in the
        // terminal, so the terminal starts in the agent root.
        let cwd = if dir.is_dir() {
            dir
        } else {
            let root = agent_root(&self.state_dir);
            std::fs::create_dir_all(&root)
                .map_err(|e| format!("cannot create {}: {e}", root.display()))?;
            root
        };
        let mut args = vec![
            "--state-dir".to_owned(),
            self.state_dir.to_string_lossy().into_owned(),
            word.to_owned(),
            spec.repo.clone(),
            "--branch".to_owned(),
            spec.default_branch.clone(),
            "--origin".to_owned(),
            spec.origin.clone(),
        ];
        if let Some(n) = spec.doc {
            args.extend(["--ticket".to_owned(), n.to_string()]);
        }
        if let Some(file) = &spec.resume {
            args.extend(["--resume".to_owned(), file.clone()]);
        }
        let mut env = vec![("ZEUGHAUS_SESSION".to_owned(), spec.id.to_string())];
        if !spec.ci.is_empty() {
            env.push(("ZEUGHAUS_CI".to_owned(), spec.ci.clone()));
        }
        let machines = machines_env(spec);
        if !machines.is_empty() {
            env.push(("ZEUGHAUS_MACHINES".to_owned(), machines));
        }
        let profile = Profile {
            label,
            program: Some(cli_program(&self.exe)),
            args,
            cwd: Some(cwd),
            env,
            scrollback_rows: 20_000,
        };
        // Plan sessions and masters open as tabs in their repository's
        // locked group, where they are seen working; closing the tab
        // stops the session.
        let placement = OwnedPlacement::Project(spec.origin.clone());
        let TerminalId(terminal) = self.mux.spawn_owned(
            profile,
            Wal::Capped,
            Dimensions { cols: 80, rows: 24 },
            None,
            placement,
            zeughaus_link::ActivityKind::Session,
        )?;
        Ok(terminal)
    }

    fn close(&self, terminal: u64) -> Result<(), String> {
        self.mux.close_terminal(TerminalId(terminal))
    }

    fn state(&self, terminal: u64) -> Option<Option<zeughaus_mux::ExitState>> {
        self.mux.terminal_state(TerminalId(terminal))
    }

    fn keeps_terminals(&self) -> bool {
        self.mux.keeps_terminals()
    }
}

/// The profile of a shell in the work checkout of `origin`: `zeughaus-cli
/// work`, which clones the checkout first when it is missing and then
/// becomes the user's shell there. `exe` is this process's binary.
#[cfg(unix)]
pub fn work_profile(
    state_dir: &Path,
    exe: &Path,
    origin: &str,
    branch: &str,
) -> Result<Profile, String> {
    let root = work_root().ok_or("no work root: HOME is not set")?;
    let dir = checkout_of(&root, origin)?;
    let name = origin.rsplit('/').next().unwrap_or(origin);
    let cwd = if dir.is_dir() {
        dir
    } else {
        std::fs::create_dir_all(&root)
            .map_err(|e| format!("cannot create {}: {e}", root.display()))?;
        root
    };
    Ok(Profile {
        label: format!("~/work/{name}"),
        program: Some(cli_program(exe)),
        args: vec![
            "--state-dir".to_owned(),
            state_dir.to_string_lossy().into_owned(),
            "work".to_owned(),
            origin.to_owned(),
            "--branch".to_owned(),
            branch.to_owned(),
        ],
        cwd: Some(cwd),
        env: Vec::new(),
        scrollback_rows: 20_000,
    })
}

/// What the master of ticket `number` of `repo` said last: from the
/// newest omp session file of the ticket's masters, cut to
/// `MAX_REPORT_BYTES`; `None` when there is none or it says nothing.
pub fn transcript_report(state_dir: &Path, repo: &str, number: u64) -> Option<String> {
    let file = earlier_session(&master_sessions(state_dir, repo, number))?;
    let text = last_assistant_text(&std::fs::read_to_string(file).ok()?)?;
    let report = zeughaus_link::report_text(&text);
    (!report.is_empty()).then(|| report.to_owned())
}

/// The text of the last assistant message that has any in an omp session
/// file (JSON lines), its text parts joined by a blank line; `None`
/// without one. Lines that do not parse are skipped.
fn last_assistant_text(jsonl: &str) -> Option<String> {
    jsonl.lines().rev().find_map(|line| {
        let entry: serde_json::Value = serde_json::from_str(line).ok()?;
        if entry["type"] != "message" || entry["message"]["role"] != "assistant" {
            return None;
        }
        let texts: Vec<&str> = entry["message"]["content"]
            .as_array()?
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .filter(|text| !text.trim().is_empty())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_is_the_last_assistant_text() {
        let jsonl = [
            r#"{"type":"session","id":"s"}"#,
            r##"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"# Report\n\nAll done."}]}}"##,
            r#"{"type":"message","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hm"},{"type":"toolCall","name":"bash"}]}}"#,
            r#"{"type":"message","message":{"role":"toolResult","content":[{"type":"text","text":"ok"}]}}"#,
            "not json",
            r#"{"type":"custom","customType":"session_exit"}"#,
        ]
        .join("\n");
        assert_eq!(
            last_assistant_text(&jsonl).as_deref(),
            Some("# Report\n\nAll done.")
        );
        let user_only = r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"go"}]}}"#;
        assert_eq!(last_assistant_text(user_only), None);
    }
}

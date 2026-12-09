//! Whether a terminal whose child exited closes by itself.
//!
//! `close_on_exit` in the user's `zeughaus.toml` (in the state directory of
//! the user's worker): `always` (the default), `success` (only after exit
//! code 0) or `never`. It applies to shells and agent sessions; the
//! terminal of a run (a job, a triggered run, a CI job, maintenance) is
//! closed by whoever waits for the run. The file is read at each decision,
//! so a change applies to the next exit without a restart.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use zeughaus_link::ActivityKind;
use zeughaus_link::daemon::RunExit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOnExit {
    Always,
    Success,
    Never,
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    close_on_exit: Option<String>,
}

/// The policy `<state-dir>/zeughaus.toml` names; [`CloseOnExit::Always`]
/// without the file, the key, or with a value it does not know.
pub fn policy(state_dir: &Path) -> CloseOnExit {
    let text = std::fs::read_to_string(state_dir.join("zeughaus.toml")).unwrap_or_default();
    parse(&text)
}

fn parse(text: &str) -> CloseOnExit {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let value = toml::from_str::<File>(text)
        .ok()
        .and_then(|file| file.close_on_exit);
    match value.as_deref() {
        None | Some("always") => CloseOnExit::Always,
        Some("success") => CloseOnExit::Success,
        Some("never") => CloseOnExit::Never,
        Some(_) => {
            if !WARNED.swap(true, Ordering::Relaxed) {
                eprintln!("[daemon] zeughaus.toml: close_on_exit must be always, success or never");
            }
            CloseOnExit::Always
        }
    }
}

/// Whether a terminal of `kind` whose child ended with `exit` closes now: a
/// shell or an agent session as the policy says, the terminal of a run
/// never. Nor one whose log a CI archives (`archived`): its shim ends by
/// itself once the CI holds the end of the log, and a close would leave the
/// CI 30 s to catch up.
pub fn closes(policy: CloseOnExit, exit: &RunExit, kind: ActivityKind, archived: bool) -> bool {
    if archived || !matches!(kind, ActivityKind::Shell | ActivityKind::Session) {
        return false;
    }
    match policy {
        CloseOnExit::Always => true,
        CloseOnExit::Success => exit.code == Some(0),
        CloseOnExit::Never => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_defaults_to_always() {
        assert_eq!(parse(""), CloseOnExit::Always);
        assert_eq!(parse("ci = [\"weida://x/\"]\n"), CloseOnExit::Always);
        assert_eq!(parse("close_on_exit = \"success\"\n"), CloseOnExit::Success);
        assert_eq!(parse("close_on_exit = \"never\"\n"), CloseOnExit::Never);
        assert_eq!(
            parse("close_on_exit = \"sometimes\"\n"),
            CloseOnExit::Always
        );
        assert_eq!(parse("close_on_exit = 3\n"), CloseOnExit::Always);
    }

    #[test]
    fn only_shells_and_sessions_close_as_the_policy_says() {
        let ok = RunExit {
            code: Some(0),
            killed: false,
        };
        let failed = RunExit {
            code: Some(2),
            killed: false,
        };
        let signalled = RunExit {
            code: None,
            killed: true,
        };
        let shell =
            |policy: CloseOnExit, exit: &RunExit| closes(policy, exit, ActivityKind::Shell, false);
        assert!(shell(CloseOnExit::Always, &failed));
        assert!(closes(
            CloseOnExit::Always,
            &signalled,
            ActivityKind::Session,
            false
        ));
        assert!(closes(
            CloseOnExit::Success,
            &ok,
            ActivityKind::Session,
            false
        ));
        assert!(!shell(CloseOnExit::Success, &failed));
        assert!(!shell(CloseOnExit::Success, &signalled));
        assert!(!shell(CloseOnExit::Never, &ok));
        assert!(
            !closes(CloseOnExit::Always, &ok, ActivityKind::Session, true),
            "an archived session ends by itself"
        );
        for run in [
            ActivityKind::Job,
            ActivityKind::Trigger,
            ActivityKind::CiJob,
            ActivityKind::Maintenance,
        ] {
            assert!(!closes(CloseOnExit::Always, &ok, run, false), "{run:?}");
        }
    }
}

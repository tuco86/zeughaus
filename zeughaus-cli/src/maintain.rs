//! `zh maintenance list`: the state of `<state-dir>/maintain.toml`'s tasks,
//! one line each, from the records the worker writes when it runs them. It
//! only reads files, so it runs beside a serving worker.

use std::path::Path;

use serde_json::json;
use zeughaus_link::maintain::{self, Outcome};

use crate::exit::{Answer, Failure};

pub fn list(state_dir: &Path) -> Result<Answer, Failure> {
    report(state_dir, crate::now_secs()).map_err(Failure::from)
}

/// One line per task at `now`, and the records for `--json`. An error is a
/// `maintain.toml` that cannot be read or does not hold.
fn report(state_dir: &Path, now: u64) -> Result<Answer, String> {
    let Some(tasks) = maintain::load(state_dir)? else {
        return Ok(Answer::new(
            format!(
                "no tasks: {} does not exist",
                state_dir.join(maintain::CONFIG_FILE).display()
            ),
            json!([]),
        ));
    };
    let mut lines = Vec::with_capacity(tasks.len());
    let mut records = Vec::with_capacity(tasks.len());
    for task in &tasks {
        let mut line = format!("{}  every {} min  ", task.name, task.every_minutes);
        let state = maintain::load_state(state_dir, &task.name);
        match &state {
            None => line.push_str("never"),
            Some(state) => {
                let status = state
                    .outcome()
                    .map_or_else(|| "running".to_owned(), Outcome::label);
                line.push_str(&format!(
                    "{status}  {} ago",
                    age(now.saturating_sub(state.started))
                ));
                if let Some(run) = &state.run {
                    line.push_str(&format!("  {run}"));
                }
            }
        }
        lines.push(line);
        records.push(json!({
            "name": task.name,
            "every_minutes": task.every_minutes,
            "state": state,
        }));
    }
    Ok(Answer::new(lines.join("\n"), json!(records)))
}

/// `5 s`, `3 min`, `2 h`, `4 d`.
pub(crate) fn age(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s} s"),
        s if s < 3_600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h", s / 3_600),
        s => format!("{} d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`).
    mod io {
        use zeughaus_link::files;
        use zeughaus_link::maintain::State;

        use super::*;

        fn state(started: u64) -> State {
            State {
                started,
                finished: Some(started + 5),
                code: Some(0),
                killed: false,
                run: Some("/runs/7".to_owned()),
                terminal: Some(12),
            }
        }

        #[test]
        fn the_report_names_every_task() {
            let dir =
                std::env::temp_dir().join(format!("zeughaus-maintain-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            assert!(report(&dir, 0).unwrap().text.starts_with("no tasks"));
            std::fs::write(
                dir.join(maintain::CONFIG_FILE),
                "[[task]]\nname = \"ok\"\ncommand = [\"a\"]\nevery_minutes = 5\n\
             [[task]]\nname = \"bad\"\ncommand = [\"b\"]\nevery_minutes = 5\n\
             [[task]]\nname = \"new\"\ncommand = [\"c\"]\nevery_minutes = 5\n",
            )
            .unwrap();
            files::write_json(&maintain::state_path(&dir, "ok"), &state(1_000)).unwrap();
            let mut failed = state(1_000);
            failed.code = Some(3);
            files::write_json(&maintain::state_path(&dir, "bad"), &failed).unwrap();
            let answer = report(&dir, 1_000 + 7_300).unwrap();
            let lines: Vec<&str> = answer.text.lines().collect();
            assert_eq!(lines[0], "ok  every 5 min  ok  2 h ago  /runs/7");
            assert_eq!(lines[1], "bad  every 5 min  exit 3  2 h ago  /runs/7");
            assert_eq!(lines[2], "new  every 5 min  never");
            assert_eq!(answer.json[0]["state"]["code"], 0);
            assert_eq!(answer.json[2]["state"], serde_json::Value::Null);
            std::fs::write(dir.join(maintain::CONFIG_FILE), "[[task]]\nname = \"x\"\n").unwrap();
            assert!(report(&dir, 0).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

//! The `timeout` subcommand through the built binary, as a host job's
//! `inner.sh` (or a Windows runner's `launch.ps1`) runs it.

/// Tests that touch the filesystem, network, processes or real time: the
/// integration tier (`.config/nextest.toml`).
mod io {
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn runner() -> Command {
        Command::new(env!("CARGO_BIN_EXE_zeughausd"))
    }

    /// `script` run by this host's shell: `sh -c` on unix, PowerShell on
    /// Windows, whose jobs are `.ps1` files.
    fn shell(script: &str) -> Vec<&str> {
        if cfg!(windows) {
            vec!["powershell", "-NoProfile", "-Command", script]
        } else {
            vec!["sh", "-c", script]
        }
    }

    #[test]
    fn a_program_past_its_deadline_is_ended_and_exits_124() {
        let sleep = if cfg!(windows) {
            "Start-Sleep 5"
        } else {
            "sleep 5"
        };
        let started = Instant::now();
        let status = runner()
            .args(["timeout", "1", "--"])
            .args(shell(sleep))
            .status()
            .expect("run the runner");
        assert_eq!(status.code(), Some(124));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_program_that_ends_in_time_keeps_its_exit_code() {
        let status = runner()
            .args(["timeout", "5", "--"])
            .args(shell("exit 3"))
            .status()
            .expect("run the runner");
        assert_eq!(status.code(), Some(3));
    }

    #[test]
    fn a_flag_of_the_runner_after_the_separator_belongs_to_the_program() {
        let program: &[&str] = if cfg!(windows) {
            &["cmd", "/c", "echo"]
        } else {
            &["sh", "-c", "printf '%s\\n' \"$0 $1\""]
        };
        let output = runner()
            .args(["timeout", "5", "--"])
            .args(program)
            .args(["--state-dir", "x"])
            .output()
            .expect("run the runner");
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            "--state-dir x"
        );
    }

    #[test]
    fn a_program_that_cannot_run_exits_127() {
        let status = runner()
            .args(["timeout", "5", "--", "/nonexistent/zeughaus-program"])
            .status()
            .expect("run the runner");
        assert_eq!(status.code(), Some(127));
    }

    /// Whether process `pid` is gone within `within`. One that is not is
    /// killed, so a failing test leaves nothing behind.
    #[cfg(unix)]
    fn ended_within(pid: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            let alive = Command::new("kill")
                .args(["-0", pid])
                .status()
                .expect("run kill")
                .success();
            if !alive {
                return true;
            }
            if Instant::now() >= deadline {
                let _ = Command::new("kill").args(["-9", pid]).status();
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_background_process_ends_with_the_program() {
        let output = runner()
            .args(["timeout", "5", "--", "sh", "-c"])
            .arg("sleep 6011 >/dev/null 2>&1 & echo $!")
            .output()
            .expect("run the runner");
        assert_eq!(output.status.code(), Some(0));
        let pid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            ended_within(&pid, Duration::from_secs(5)),
            "the background sleep {pid} outlived the program"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_group_member_that_ignores_the_deadline_ends_too() {
        let started = Instant::now();
        let output = runner()
            .args(["timeout", "1", "--", "sh", "-c"])
            .arg("(trap '' TERM; exec sleep 6012) >/dev/null 2>&1 & echo $!; wait")
            .output()
            .expect("run the runner");
        assert_eq!(output.status.code(), Some(124));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        let pid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            ended_within(&pid, Duration::from_secs(5)),
            "the sleep {pid} that ignores TERM outlived the deadline"
        );
    }

    /// Whether process `pid` is gone within `within`. One that is not is
    /// killed, so a failing test leaves nothing behind.
    #[cfg(windows)]
    fn ended_within(pid: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let alive = format!("if (Get-Process -Id {pid} -ErrorAction Ignore) {{ exit 1 }}");
        loop {
            let gone = Command::new("powershell")
                .args(["-NoProfile", "-Command", &alive])
                .status()
                .expect("run powershell")
                .success();
            if gone {
                return true;
            }
            if Instant::now() >= deadline {
                let _ = Command::new("taskkill").args(["/F", "/PID", pid]).status();
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// rustup's self-update on Windows: a helper finishes the work after the
    /// program exited, and must not be killed with it.
    #[test]
    #[cfg(windows)]
    fn a_helper_left_behind_finishes_before_the_run_ends() {
        let marker =
            std::env::temp_dir().join(format!("zeughaus-timeout-helper-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let script = format!(
            "Start-Process powershell -NoNewWindow -ArgumentList '-NoProfile -Command \
             \"Start-Sleep -Milliseconds 1500; Set-Content -LiteralPath ''{}'' done\"'",
            marker.display()
        );
        let status = runner()
            .args(["timeout", "30", "--"])
            .args(shell(&script))
            .status()
            .expect("run the runner");
        let finished = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert_eq!(status.code(), Some(0));
        assert!(finished, "the helper was ended before it wrote its file");
    }

    #[test]
    #[cfg(windows)]
    fn a_leftover_that_does_not_end_is_ended_after_its_grace() {
        let started = Instant::now();
        let output = runner()
            .args(["timeout", "60", "--"])
            .args(shell(
                "(Start-Process powershell -NoNewWindow -PassThru \
                 -ArgumentList '-NoProfile -Command Start-Sleep 6013').Id",
            ))
            .output()
            .expect("run the runner");
        assert_eq!(output.status.code(), Some(0));
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        let pid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            ended_within(&pid, Duration::from_secs(5)),
            "the leftover {pid} outlived its grace"
        );
    }
}

//! The zeughaus command line: what a script, an agent or a terminal asks of
//! the CI and of a host, beside the daemon that serves.
//!
//! `mcp` gives an agent the CI's pipelines and manual job runs as tools, `ci`
//! answers a script's question to that CI, `claude` is the CI's Claude
//! sign-in, `plan`, `master` and `work` are the agent sessions and work
//! shells a worker opens in a terminal, `trigger` and `hold` talk to a
//! user's worker on a host, `hosts` lists the hosts and the route to each,
//! `term` lists, reads, types into and opens a host's terminals, `maintain`
//! reports the worker's maintenance tasks, `tidy` keeps the checkouts of the
//! CI's repositories on this host, `release` makes and checks signed release
//! bundles, and `version` names the build. None of them serves or takes a
//! lock, so each runs beside the daemon and the worker of the same state
//! directory.
//!
//! A host is reached as an editor reaches it ([`hosts`]): its own socket on
//! this machine, else a direct dial, else through a CI.

mod agents;
mod claude;
mod hosts;
mod maintain;
mod mcp;
mod release;
#[cfg(test)]
mod sim;
mod term;
#[cfg(unix)]
mod tidy;
#[cfg(windows)]
mod winjob;
mod worker;

use std::path::PathBuf;
use std::process::ExitCode;

use zeughaus_link::credentials;

/// What the binary accepts.
pub(crate) const USAGE: &str = "\
usage: zeughaus-cli [--state-dir <dir>] <subcommand>
       zeughaus-cli mcp [--ci <url>]
       zeughaus-cli ci repo [--json] [<path>]
       zeughaus-cli ci find [--json] <repo> <sha>
       zeughaus-cli ci doc [--json] <repo> <number>
       zeughaus-cli ci reevaluate [--json] <repo> <number>
       zeughaus-cli ci plan-write [--json] [--ticket <n>] [--omp-session <file>] <repo> <file>
       zeughaus-cli ci wait <repo> <number|sha> [<job>]
       zeughaus-cli ci overdue <repo> <number> <job>
       zeughaus-cli ci session [--json] <id>
       zeughaus-cli ci open-session [--json] [--runner <runner>] <repo>
       zeughaus-cli ci claim [--json] <repo> ticket|pipeline <n>
       zeughaus-cli ci renew
       zeughaus-cli ci release [<repo> ticket|pipeline <n>]
       zeughaus-cli ci responsible [--json] <repo> <n>
       zeughaus-cli ci ask <file>
       zeughaus-cli ci ask-close
       zeughaus-cli claude login [--ci <url>] [--no-browser] | status [--ci <url>] | token [--ci <url>]
       zeughaus-cli plan <repo> --branch <branch> --origin <origin> [--ticket <n> [--resume <file>]]
       zeughaus-cli master <repo> --ticket <n> --branch <branch> --origin <origin>
       zeughaus-cli work <host/owner/name> [--branch <branch>]
       zeughaus-cli trigger [--host <host>] [--user <user>] <node-id> [payload]
       zeughaus-cli hold [--host <host>] [--user <user>] on|off
       zeughaus-cli hosts
       zeughaus-cli term list [--host <host>] [--user <user>]
       zeughaus-cli term dump [--host <host>] [--user <user>] <n> [--rows <N>]
       zeughaus-cli term dump --ci <session> [--rows <N>]
       zeughaus-cli term send [--host <host>] [--user <user>] <n> <text>
       zeughaus-cli term spawn [--host <host>] [--user <user>]
       zeughaus-cli maintain
       zeughaus-cli tidy [--dry-run] [--list]
       zeughaus-cli release keygen <file>
       zeughaus-cli release bundle --channel <c> --build <n> --sha <sha> --version <v> --out <dir> <file>...
       zeughaus-cli release stamp <build> <file>...
       zeughaus-cli release verify <dir>
       zeughaus-cli version";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Before `--state-dir` is looked for: `release` takes no state
    // directory, and the files it is given are its arguments whatever their
    // names.
    if args.first().map(String::as_str) == Some("release") {
        return release(&args[1..]);
    }
    let state_dir = match state_dir(&args) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("[zeughaus-cli] {e}");
            return ExitCode::FAILURE;
        }
    };
    // `--state-dir <path>` may stand anywhere; what is left names the
    // subcommand and its arguments.
    let mut positional: Vec<String> = Vec::with_capacity(args.len());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--state-dir" {
            rest.next();
        } else {
            positional.push(arg.clone());
        }
    }
    let state_dir = state_dir.as_path();
    match positional.first().map(String::as_str) {
        // A server, not a command: it runs until its input ends and writes
        // nothing to stdout but protocol messages.
        Some("mcp") => mcp::run(&positional[1..], state_dir),
        // A question to the CI that is answered on stdout: it starts no
        // server, so a script can ask beside a worker.
        Some("ci") => mcp::cli(&positional[1..], state_dir),
        // The CI's Claude sign-in through this machine's browser.
        Some("claude") => claude::run(&positional[1..], state_dir),
        // An agent session in the terminal it was started in: it runs until
        // the session ends, beside the worker that started it.
        Some("plan") => agents::plan(&positional[1..], state_dir),
        Some("master") => agents::master(&positional[1..], state_dir),
        Some("work") => agents::work(&positional[1..], state_dir),
        // A user's worker on a host, by a routed exchange.
        Some("trigger") => worker::trigger(&positional[1..], state_dir),
        Some("hold") => worker::hold(&positional[1..], state_dir),
        Some("hosts") => hosts::list(&positional[1..], state_dir),
        Some("term") => term::run_term(&positional[1..], state_dir),
        Some("maintain") => maintain::run(&positional[1..], state_dir),
        #[cfg(unix)]
        Some("tidy") => tidy::run(&positional[1..], state_dir),
        #[cfg(not(unix))]
        Some("tidy") => {
            eprintln!("[tidy] not supported on this platform");
            ExitCode::FAILURE
        }
        // What the build jobs ask a stamped binary: the answer must not
        // depend on anything but the binary.
        Some("version") if positional.len() == 1 => {
            println!(
                "{} build {}",
                env!("CARGO_PKG_VERSION"),
                zeughaus_update::manifest::own_build()
            );
            ExitCode::SUCCESS
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
        Some(other) => {
            eprintln!("[zeughaus-cli] unknown subcommand {other:?}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// The state directory whose `client.pem` this process presents and whose
/// files it reads, from `--state-dir <path>`. Without it,
/// [`credentials::state_dir`] decides, which `ZEUGHAUS_STATE_DIR` already
/// overrides.
fn state_dir(args: &[String]) -> Result<PathBuf, String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--state-dir" {
            let path = args.next().ok_or("--state-dir needs a path argument")?;
            return Ok(PathBuf::from(path));
        }
    }
    Ok(credentials::state_dir())
}

/// `release`: makes or checks a signed release bundle and prints what it
/// did.
fn release(args: &[String]) -> ExitCode {
    let command = match release::parse(args) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("[release] {e}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match command.run() {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[release] {e}");
            ExitCode::FAILURE
        }
    }
}

/// Seconds since the unix epoch.
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

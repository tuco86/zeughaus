//! The runner binary's subcommands: `trigger` and `hold` as a client of a
//! running runner, `maintain` as a reader of its maintenance records,
//! `tidy` as the keeper of the CI repositories' checkouts on this host,
//! `timeout` as the deadline a host CI job runs under, `release` as the tool
//! that makes and checks signed release bundles, `mcp` as the server that
//! gives an agent the CI's pipelines and try runs as tools, `ci` as the
//! answer to a script that asks that CI about a checkout, a commit or a
//! plan, `plan` and `master` as the agent sessions an editor opens in a
//! runner's terminal, and `version`, `update` and `install` for the
//! self-updater.
//!
//! `trigger` and `hold` talk to the endpoint a runner printed at start
//! (`[runner] weida endpoint weida://sha256:<fp>@host:port/`) with the client
//! identity of this machine's state directory, the same one an editor
//! presents. A script, a cron entry or a webhook relay names the runner it
//! means, and the fingerprint in the URL is what makes that safe.
//!
//! ```text
//! zeughausd trigger <endpoint> <node-id> [payload]
//! zeughausd hold <endpoint> on|off
//! zeughausd mcp [--ci <url>]
//! zeughausd ci repo [--json] [<path>]
//! zeughausd ci find [--json] <repo> <sha>
//! zeughausd ci doc [--json] <repo> <number>
//! zeughausd ci reevaluate [--json] <repo> <number>
//! zeughausd ci plan-write [--json] [--ticket <n>] [--omp-session <file>] <repo> <file>
//! zeughausd ci wait <repo> <number|sha> [<job>]
//! zeughausd ci overdue <repo> <number> <job>
//! zeughausd ci session [--json] <id>
//! zeughausd ci claim [--json] <repo> ticket|pipeline <n>
//! zeughausd ci renew
//! zeughausd ci release [<repo> ticket|pipeline <n>]
//! zeughausd ci responsible [--json] <repo> <n>
//! zeughausd ci ask <file>
//! zeughausd ci ask-close
//! zeughausd plan <repo> --branch <branch> --origin <origin> [--ticket <n> [--resume <file>]]
//! zeughausd master <repo> --ticket <n> --branch <branch> --origin <origin>
//! zeughausd maintain
//! zeughausd tidy [--dry-run] [--list]
//! zeughausd claude login [--ci <url>] [--no-browser] | status [--ci <url>] | token [--ci <url>]
//! zeughausd timeout <seconds> -- <program> [args..]
//! zeughausd image-lock <file> -- <program> [args..]
//! zeughausd release keygen <file>
//! zeughausd release bundle --channel <c> --build <n> --sha <sha> --version <v> --out <dir> <file>...
//! zeughausd release stamp <build> <file>...
//! zeughausd release verify <dir>
//! zeughausd version
//! zeughausd update status|rollback
//! zeughausd install <desktop|macos|service|windows> [--channel <c>] [--feed-addr <a>] [--bin-dir <dir>] [--from <dir>] [--no-service]
//! ```

use std::path::Path;
use std::process::ExitCode;

use weida::{ClientTls, EndpointAddr, Runtime, RuntimeConfig, TransferMeta, Trust};
use zeughaus_link::{
    HOLD_PATH, HoldReply, HoldRequest, MAX_HOLD_BYTES, TRIGGERS_PATH, TriggerRequest, credentials,
};

/// What the binary accepts. A worker serves on whatever state directory it
/// is given, so an argument it does not know must never fall through to
/// serving: a second worker on the same state directory takes the first
/// one's terminals.
pub(crate) const USAGE: &str = "\
usage: zeughausd worker [--state-dir <dir>] [--feed-addr <host:port>] [--keep-runs <n>]
       zeughausd trigger <endpoint> <node-id> [payload]
       zeughausd hold <endpoint> on|off
       zeughausd mcp [--ci <url>]
       zeughausd ci repo [--json] [<path>]
       zeughausd ci find [--json] <repo> <sha>
       zeughausd ci doc [--json] <repo> <number>
       zeughausd ci reevaluate [--json] <repo> <number>
       zeughausd ci plan-write [--json] [--ticket <n>] [--omp-session <file>] <repo> <file>
       zeughausd ci wait <repo> <number|sha> [<job>]
       zeughausd ci overdue <repo> <number> <job>
       zeughausd ci session [--json] <id>
       zeughausd ci claim [--json] <repo> ticket|pipeline <n>
       zeughausd ci renew
       zeughausd ci release [<repo> ticket|pipeline <n>]
       zeughausd ci responsible [--json] <repo> <n>
       zeughausd ci ask <file>
       zeughausd ci ask-close
       zeughausd plan <repo> --branch <branch> --origin <origin> [--ticket <n> [--resume <file>]]
       zeughausd master <repo> --ticket <n> --branch <branch> --origin <origin>
       zeughausd maintain
       zeughausd tidy [--dry-run] [--list]
       zeughausd claude login [--ci <url>] [--no-browser] | status [--ci <url>] | token [--ci <url>]
       zeughausd timeout <seconds> -- <program> [args..]
       zeughausd image-lock <file> -- <program> [args..]
       zeughausd release keygen <file>
       zeughausd release bundle --channel <c> --build <n> --sha <sha> --version <v> --out <dir> <file>...
       zeughausd release stamp <build> <file>...
       zeughausd release verify <dir>
       zeughausd version
       zeughausd update status|rollback
       zeughausd install <desktop|macos|service|windows> [--channel <c>] [--feed-addr <a>] [--bin-dir <dir>] [--from <dir>] [--no-service]";

/// Runs `timeout` if the first argument names it. Checked before the serving
/// flags are read and before `--state-dir` is stripped: everything after the
/// `--` belongs to the program, and a program may have flags of that name.
pub fn timeout(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("timeout") {
        return None;
    }
    let code = match crate::timeout::parse(&args[1..]) {
        Ok(request) => ExitCode::from(crate::timeout::run(&request) as u8),
        Err(e) => {
            eprintln!("[timeout] {e}");
            ExitCode::from(125)
        }
    };
    Some(code)
}

/// Runs `image-lock` if the first argument names it. Checked early, like
/// `timeout`: everything after the `--` belongs to the program.
pub fn image_lock(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("image-lock") {
        return None;
    }
    let code = match crate::image_lock::parse(&args[1..]) {
        Ok(request) => ExitCode::from(crate::image_lock::run(&request) as u8),
        Err(e) => {
            eprintln!("[image-lock] {e}");
            ExitCode::from(125)
        }
    };
    Some(code)
}

/// Runs `release` if the first argument names it. Checked early, like
/// `timeout`: it neither serves nor takes the state directory's lock, so the
/// CI's publish job can run it as the user whose runner holds that lock, and
/// the serving flags are not read from its arguments.
pub fn release(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("release") {
        return None;
    }
    let command = match crate::release::parse(&args[1..]) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("[release] {e}\n{USAGE}");
            return Some(ExitCode::FAILURE);
        }
    };
    Some(match command.run() {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[release] {e}");
            ExitCode::FAILURE
        }
    })
}

/// Runs a subcommand if the first argument names one. `None` means the
/// arguments are the runner's own and the process should serve.
///
/// `--state-dir <path>` is the one flag both modes share; it is already
/// resolved into `state_dir` and is removed here so it can stand anywhere.
pub fn run(args: &[String], state_dir: &Path) -> Option<ExitCode> {
    let mut positional: Vec<String> = Vec::with_capacity(args.len());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--state-dir" {
            rest.next();
        } else {
            positional.push(arg.clone());
        }
    }
    let command = match positional.first().map(String::as_str) {
        // A server, not a command: it runs until its input ends and writes
        // nothing to stdout but protocol messages.
        Some("mcp") => return Some(crate::mcp::run(&positional[1..], state_dir)),
        // A question to the CI that is answered on stdout: it starts no
        // server and takes no lock, so a script can ask beside a runner.
        Some("ci") => return Some(crate::mcp::cli(&positional[1..], state_dir)),
        // The CI's Claude sign-in through this machine's browser.
        Some("claude") => return Some(crate::claude::run(&positional[1..], state_dir)),
        // An agent session in the terminal it was started in: it runs until
        // the session ends, beside the runner that started it.
        Some("plan") => return Some(crate::agents::plan(&positional[1..], state_dir)),
        Some("master") => return Some(crate::agents::master(&positional[1..], state_dir)),
        Some("work") => return Some(crate::agents::work(&positional[1..], state_dir)),
        Some("trigger") => parse_trigger(&positional[1..]),
        Some("hold") => parse_hold(&positional[1..]),
        Some("maintain") => return Some(maintain(&positional[1..], state_dir)),
        #[cfg(unix)]
        Some("tidy") => return Some(crate::tidy::run(&positional[1..], state_dir)),
        #[cfg(not(unix))]
        Some("tidy") => {
            eprintln!("[tidy] not supported on this platform");
            return Some(ExitCode::FAILURE);
        }
        // What the updater runs a new binary with before it trusts it: the
        // answer must not depend on anything but the binary.
        Some("version") if positional.len() == 1 => {
            println!(
                "{} build {}",
                env!("CARGO_PKG_VERSION"),
                zeughaus_update::manifest::own_build()
            );
            return Some(ExitCode::SUCCESS);
        }
        Some("update") => return Some(update(&positional[1..], state_dir)),
        Some("install") => {
            return Some(match crate::install::run(&positional[1..], state_dir) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[install] {e}");
                    ExitCode::FAILURE
                }
            });
        }
        Some("worker") => {
            return match check_serve_args(&positional[1..]) {
                Ok(ServeArgs::Serve) => None,
                Ok(ServeArgs::Help) => {
                    println!("{USAGE}");
                    Some(ExitCode::SUCCESS)
                }
                Err(e) => {
                    eprintln!("[worker] {e}\n{USAGE}");
                    Some(ExitCode::FAILURE)
                }
            };
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            return Some(ExitCode::SUCCESS);
        }
        // Nothing serves without being asked to: a bare invocation says what
        // the binary does.
        None => {
            eprintln!("{USAGE}");
            return Some(ExitCode::FAILURE);
        }
        Some(other) => {
            eprintln!("[zeughausd] unknown subcommand {other:?}\n{USAGE}");
            return Some(ExitCode::FAILURE);
        }
    };
    let command = match command {
        Ok(command) => command,
        Err(e) => {
            eprintln!("[runner] {e}");
            return Some(ExitCode::FAILURE);
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[runner] cannot start the async runtime: {e}");
            return Some(ExitCode::FAILURE);
        }
    };
    let outcome = rt.block_on(command.send(state_dir));
    Some(match outcome {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[runner] {e}");
            ExitCode::FAILURE
        }
    })
}

/// `maintain`: prints the state of `<state-dir>/maintain.toml`'s tasks. It
/// only reads files, so it runs beside a serving runner.
fn maintain(args: &[String], state_dir: &Path) -> ExitCode {
    if !args.is_empty() {
        eprintln!("[runner] maintain takes no arguments\n{USAGE}");
        return ExitCode::FAILURE;
    }
    match crate::maintain::report(state_dir) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[maintain] {e}");
            ExitCode::FAILURE
        }
    }
}

/// `update status|rollback`: what the self-updater installed, and the way
/// back to the build before. It only touches files, so it runs beside a
/// serving runner, which a rollback asks to be restarted.
fn update(args: &[String], state_dir: &Path) -> ExitCode {
    let answer = std::env::current_exe()
        .map_err(|e| format!("this executable cannot be located: {e}"))
        .and_then(|exe| {
            zeughaus_update::command(args, state_dir, &exe, zeughaus_update::Product::Daemon)
        });
    match answer {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[update] {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ServeArgs {
    Serve,
    Help,
}

/// Whether `args` (without `--state-dir`) are the serving mode's own. The
/// values are parsed where they are used; this only refuses what no mode
/// reads.
fn check_serve_args(args: &[String]) -> Result<ServeArgs, String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(ServeArgs::Help),
            "--feed-addr" | "--keep-runs" => {
                if rest.next().is_none() {
                    return Err(format!("{arg} needs a value"));
                }
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(ServeArgs::Serve)
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Trigger {
        endpoint: String,
        request: TriggerRequest,
    },
    Hold {
        endpoint: String,
        held: bool,
    },
}

fn parse_trigger(args: &[String]) -> Result<Command, String> {
    let [endpoint, node_id, rest @ ..] = args else {
        return Err("usage: zeughausd trigger <endpoint> <node-id> [payload]".to_owned());
    };
    let node_id = node_id
        .parse::<u64>()
        .map_err(|_| format!("node id {node_id:?} is not a number"))?;
    let payload = match rest {
        [] => None,
        [payload] => Some(payload.clone()),
        _ => return Err("trigger takes at most one payload argument".to_owned()),
    };
    // A press from a script or a hook: nobody in an editor asked for the
    // run, so it is shown where every editor sees it.
    Ok(Command::Trigger {
        endpoint: endpoint.clone(),
        request: TriggerRequest {
            node_id,
            payload,
            external: true,
        },
    })
}

fn parse_hold(args: &[String]) -> Result<Command, String> {
    let [endpoint, state] = args else {
        return Err("usage: zeughausd hold <endpoint> on|off".to_owned());
    };
    let held = match state.as_str() {
        "on" => true,
        "off" => false,
        other => return Err(format!("hold takes on or off, not {other:?}")),
    };
    Ok(Command::Hold {
        endpoint: endpoint.clone(),
        held,
    })
}

/// The URL of `path` on the announced root endpoint.
pub(crate) fn url_of(endpoint: &str, path: &str) -> Result<String, String> {
    let mut addr =
        EndpointAddr::parse(endpoint).map_err(|e| format!("endpoint {endpoint}: {e}"))?;
    addr.path = path.to_owned();
    Ok(addr.to_string())
}

impl Command {
    /// Dials with the client identity of `state_dir`.
    async fn send(self, state_dir: &Path) -> Result<String, String> {
        let identity = credentials::load_client_identity(state_dir).ok_or_else(|| {
            format!(
                "no client identity in {}: a runner that requires a client refuses \
                 this dial (start a runner under this state directory once, or copy \
                 its client.pem here)",
                state_dir.display()
            )
        })?;
        let tls = ClientTls::new(Trust::by_address()).with_identity(identity);
        self.deliver(tls, RuntimeConfig::default()).await
    }

    /// What is printed on success.
    async fn deliver(self, tls: ClientTls, config: RuntimeConfig) -> Result<String, String> {
        let runtime = Runtime::new(config).map_err(|e| format!("weida: {e}"))?;
        let result = match self {
            Command::Trigger { endpoint, request } => {
                let url = url_of(&endpoint, TRIGGERS_PATH)?;
                let pusher = runtime.pusher(tls);
                pusher
                    .connect(&url)
                    .await
                    .map_err(|e| format!("connect {url}: {e}"))?;
                let node_id = request.node_id;
                // The receipt matters here, unlike for an editor's press:
                // this process exits right after, and a push whose bytes are
                // still in flight would be discarded with the connection.
                let mut transfer = pusher
                    .open(TransferMeta::default())
                    .await
                    .map_err(|e| format!("trigger {node_id}: {e}"))?;
                transfer
                    .write_all(&request.encode())
                    .await
                    .map_err(|e| format!("trigger {node_id}: {e}"))?;
                transfer
                    .finish()
                    .map_err(|e| format!("trigger {node_id}: {e}"))?
                    .delivered()
                    .await
                    .map_err(|e| format!("trigger {node_id}: not delivered: {e}"))?;
                Ok(format!("triggered node {node_id}"))
            }
            Command::Hold { endpoint, held } => {
                let url = url_of(&endpoint, HOLD_PATH)?;
                let requester = runtime.requester(tls);
                requester
                    .connect(&url)
                    .await
                    .map_err(|e| format!("connect {url}: {e}"))?;
                let reply = requester
                    .request(&HoldRequest { held }.encode())
                    .await
                    .map_err(|e| format!("hold: {e}"))?;
                let encoded = reply
                    .collect(MAX_HOLD_BYTES)
                    .await
                    .map_err(|e| format!("hold: {e}"))?;
                let reply = HoldReply::decode(&encoded).ok_or("hold: malformed reply")?;
                Ok(format!(
                    "runner {}; {} run(s) live",
                    if reply.held { "held" } else { "released" },
                    reply.live_runs
                ))
            }
        };
        // A push is acknowledged only by the connection closing cleanly; a
        // shutdown that is skipped would leave the trigger in a socket the
        // process exits out from under.
        runtime.shutdown().await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn trigger_takes_an_optional_payload() {
        let bare = parse_trigger(&args(&["weida://x/", "7"])).unwrap();
        assert_eq!(
            bare,
            Command::Trigger {
                endpoint: "weida://x/".into(),
                request: TriggerRequest {
                    node_id: 7,
                    payload: None,
                    external: true,
                }
            }
        );
        let with = parse_trigger(&args(&["weida://x/", "7", "{\"ref\":\"main\"}"])).unwrap();
        assert_eq!(
            with,
            Command::Trigger {
                endpoint: "weida://x/".into(),
                request: TriggerRequest {
                    node_id: 7,
                    payload: Some("{\"ref\":\"main\"}".into()),
                    external: true,
                }
            }
        );
        assert!(parse_trigger(&args(&["weida://x/", "seven"])).is_err());
        assert!(parse_trigger(&args(&["weida://x/"])).is_err());
        assert!(parse_trigger(&args(&["weida://x/", "7", "a", "b"])).is_err());
    }

    #[test]
    fn hold_is_on_or_off() {
        assert_eq!(
            parse_hold(&args(&["weida://x/", "on"])).unwrap(),
            Command::Hold {
                endpoint: "weida://x/".into(),
                held: true
            }
        );
        assert_eq!(
            parse_hold(&args(&["weida://x/", "off"])).unwrap(),
            Command::Hold {
                endpoint: "weida://x/".into(),
                held: false
            }
        );
        assert!(parse_hold(&args(&["weida://x/", "maybe"])).is_err());
        assert!(parse_hold(&args(&["weida://x/"])).is_err());
    }

    #[test]
    fn only_the_serving_flags_serve() {
        // The shapes the installed units start the runner with.
        for serve in [
            &[][..],
            &["--feed-addr", "10.8.0.10:7443"][..],
            &["--keep-runs", "20"][..],
        ] {
            assert_eq!(check_serve_args(&args(serve)), Ok(ServeArgs::Serve));
        }
        assert_eq!(check_serve_args(&args(&["--help"])), Ok(ServeArgs::Help));
        assert_eq!(
            check_serve_args(&args(&["--keep-runs", "3", "-h"])),
            Ok(ServeArgs::Help)
        );
        assert!(check_serve_args(&args(&["--version"])).is_err());
        assert!(check_serve_args(&args(&["status"])).is_err());
        assert!(check_serve_args(&args(&["--keep-runs"])).is_err());
    }

    /// The push must be in the runner's hands when `send` returns: the
    /// process exits right after, and the first version of this command lost
    /// every trigger by closing the connection with the bytes still in
    /// flight. QUIC over a SimNet with the runner's own listener.
    #[tokio::test]
    async fn a_trigger_is_delivered_before_send_returns() {
        let net = weida::SimNet::new();
        let (transport, client) = crate::transport::sim::transport(&net).await;
        let puller = transport
            .listener()
            .puller(TRIGGERS_PATH)
            .expect("trigger endpoint");
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        tokio::spawn(crate::transport::accept_triggers(puller, tx));

        let command = parse_trigger(&[
            transport.url().to_string(),
            "42".to_string(),
            "payload".to_string(),
        ])
        .expect("parsed");
        let line = command
            .deliver(
                ClientTls::new(Trust::by_address()).with_identity(client),
                crate::transport::sim::config(&net),
            )
            .await
            .expect("sent");
        assert_eq!(line, "triggered node 42");

        // Already queued, or the send returned before delivery.
        let received =
            tokio::task::spawn_blocking(move || rx.recv_timeout(std::time::Duration::from_secs(5)))
                .await
                .expect("join")
                .expect("the press reached the runner");
        assert_eq!(
            received,
            TriggerRequest {
                node_id: 42,
                payload: Some("payload".to_string()),
                external: true,
            }
        );
    }
}

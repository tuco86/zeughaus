//! `trigger` and `hold`: a client of a running worker, at the endpoint it
//! printed at start (`[runner] weida endpoint weida://sha256:<fp>@host:port/`),
//! with the client identity of this machine's state directory, the same one
//! an editor presents. A script, a cron entry or a webhook relay names the
//! worker it means, and the fingerprint in the URL is what makes that safe.
//!
//! ```text
//! zeughaus-cli trigger <endpoint> <node-id> [payload]
//! zeughaus-cli hold <endpoint> on|off
//! ```

use std::path::Path;
use std::process::ExitCode;

use weida::{ClientTls, EndpointAddr, Runtime, RuntimeConfig, TransferMeta, Trust};
use zeughaus_link::{
    HOLD_PATH, HoldReply, HoldRequest, MAX_HOLD_BYTES, TRIGGERS_PATH, TriggerRequest, credentials,
};

/// `trigger <endpoint> <node-id> [payload]`: presses the node as a button.
pub fn trigger(args: &[String], state_dir: &Path) -> ExitCode {
    run("trigger", parse_trigger(args), state_dir)
}

/// `hold <endpoint> on|off`: holds the worker, or releases it.
pub fn hold(args: &[String], state_dir: &Path) -> ExitCode {
    run("hold", parse_hold(args), state_dir)
}

fn run(word: &str, command: Result<Command, String>, state_dir: &Path) -> ExitCode {
    let command = match command {
        Ok(command) => command,
        Err(e) => {
            eprintln!("[{word}] {e}");
            return ExitCode::FAILURE;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[{word}] cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(command.send(state_dir)) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("[{word}] {e}");
            ExitCode::FAILURE
        }
    }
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
        return Err("usage: zeughaus-cli trigger <endpoint> <node-id> [payload]".to_owned());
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
        return Err("usage: zeughaus-cli hold <endpoint> on|off".to_owned());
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
    use zeughaus_link::MAX_TRIGGER_BYTES;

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

    /// The push must be in the worker's hands when `send` returns: the
    /// process exits right after, and the first version of this command lost
    /// every trigger by closing the connection with the bytes still in
    /// flight. QUIC over a SimNet, to a puller like the worker's.
    #[tokio::test]
    async fn a_trigger_is_delivered_before_send_returns() {
        let net = weida::SimNet::new();
        let (endpoint, client) = crate::sim::endpoint(&net).await;
        let puller = endpoint
            .listener()
            .puller(TRIGGERS_PATH)
            .expect("trigger endpoint");
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        tokio::spawn(async move {
            while let Ok(transfer) = puller.recv().await {
                let payload = transfer.collect(MAX_TRIGGER_BYTES).await.expect("payload");
                let _ = tx.send(TriggerRequest::decode(&payload).expect("a press"));
            }
        });

        let command = parse_trigger(&[
            endpoint.url().to_string(),
            "42".to_string(),
            "payload".to_string(),
        ])
        .expect("parsed");
        let line = command
            .deliver(
                ClientTls::new(Trust::by_address()).with_identity(client),
                crate::sim::config(&net),
            )
            .await
            .expect("sent");
        assert_eq!(line, "triggered node 42");

        // Already queued, or the send returned before delivery.
        let received =
            tokio::task::spawn_blocking(move || rx.recv_timeout(std::time::Duration::from_secs(5)))
                .await
                .expect("join")
                .expect("the press reached the worker");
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

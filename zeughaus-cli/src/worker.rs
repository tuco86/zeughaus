//! `trigger` and `hold`: a user's worker on a host, reached by a routed
//! exchange to its `Service::Worker` ([`crate::hosts`]). A script, a cron
//! entry or a webhook relay presses a node or holds the worker with the
//! client key of this machine, the same one an editor presents.
//!
//! ```text
//! zeughaus-cli trigger [--host H] [--user U] <node-id> [payload]
//! zeughaus-cli hold [--host H] [--user U] on|off
//! ```
//!
//! Both are one-shot exchanges: the request half ends once written. A
//! trigger's reply is empty, and its end is the receipt: the worker has the
//! press when the command returns.

use std::path::Path;
use std::process::ExitCode;

use zeughaus_link::route::Service;
use zeughaus_link::{
    HOLD_PATH, HoldReply, HoldRequest, MAX_HOLD_BYTES, TRIGGERS_PATH, TriggerRequest,
};

use crate::hosts::{Args, Hosts, Selector, run};

/// `trigger [--host H] [--user U] <node-id> [payload]`: presses the node as
/// a button.
pub fn trigger(args: &[String], state_dir: &Path) -> ExitCode {
    let (on, request) = match parse_trigger(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("[trigger] {e}");
            return ExitCode::FAILURE;
        }
    };
    run("trigger", async move {
        let (hosts, reached) = Hosts::reach(state_dir, &on).await?;
        let node_id = request.node_id;
        let sent = hosts
            .one_shot(
                &reached,
                Service::Worker,
                TRIGGERS_PATH,
                &request.encode(),
                0,
            )
            .await;
        hosts.shutdown().await;
        sent.map_err(|e| format!("trigger {node_id}: {e}"))?;
        Ok(format!("triggered node {node_id}\n"))
    })
}

/// `hold [--host H] [--user U] on|off`: holds the worker, or releases it.
pub fn hold(args: &[String], state_dir: &Path) -> ExitCode {
    let (on, held) = match parse_hold(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("[hold] {e}");
            return ExitCode::FAILURE;
        }
    };
    run("hold", async move {
        let (hosts, reached) = Hosts::reach(state_dir, &on).await?;
        let answered = hosts
            .one_shot(
                &reached,
                Service::Worker,
                HOLD_PATH,
                &HoldRequest { held }.encode(),
                MAX_HOLD_BYTES,
            )
            .await;
        hosts.shutdown().await;
        let reply = HoldReply::decode(&answered?).ok_or("hold: malformed reply")?;
        Ok(hold_line(&reply))
    })
}

fn parse_trigger(args: &[String]) -> Result<(Selector, TriggerRequest), String> {
    let parsed = Args::parse(args, &[])?;
    let [node_id, rest @ ..] = parsed.operands.as_slice() else {
        return Err(
            "usage: zeughaus-cli trigger [--host H] [--user U] <node-id> [payload]".to_owned(),
        );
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
    let request = TriggerRequest {
        node_id,
        payload,
        external: true,
    };
    Ok((parsed.on, request))
}

fn parse_hold(args: &[String]) -> Result<(Selector, bool), String> {
    let parsed = Args::parse(args, &[])?;
    let [state] = parsed.operands.as_slice() else {
        return Err("usage: zeughaus-cli hold [--host H] [--user U] on|off".to_owned());
    };
    let held = match state.as_str() {
        "on" => true,
        "off" => false,
        other => return Err(format!("hold takes on or off, not {other:?}")),
    };
    Ok((parsed.on, held))
}

/// What `hold` prints.
fn hold_line(reply: &HoldReply) -> String {
    format!(
        "runner {}; {} run(s) live\n",
        if reply.held { "held" } else { "released" },
        reply.live_runs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn trigger_takes_an_optional_payload() {
        let (on, bare) = parse_trigger(&args(&["7"])).unwrap();
        assert_eq!(on, Selector::default());
        assert_eq!(
            bare,
            TriggerRequest {
                node_id: 7,
                payload: None,
                external: true,
            }
        );
        let (on, with) =
            parse_trigger(&args(&["--host", "home-b", "7", "{\"ref\":\"main\"}"])).unwrap();
        assert_eq!(on.host.as_deref(), Some("home-b"));
        assert_eq!(
            with,
            TriggerRequest {
                node_id: 7,
                payload: Some("{\"ref\":\"main\"}".into()),
                external: true,
            }
        );
        assert!(parse_trigger(&args(&["seven"])).is_err());
        assert!(parse_trigger(&args(&[])).is_err());
        assert!(parse_trigger(&args(&["7", "a", "b"])).is_err());
    }

    #[test]
    fn hold_is_on_or_off() {
        assert_eq!(
            parse_hold(&args(&["on", "--user", "zeughaus"])).unwrap(),
            (
                Selector {
                    host: None,
                    user: Some("zeughaus".into()),
                },
                true
            )
        );
        assert!(!parse_hold(&args(&["off"])).unwrap().1);
        assert!(parse_hold(&args(&["maybe"])).is_err());
        assert!(parse_hold(&args(&[])).is_err());
    }

    #[test]
    fn hold_says_what_the_worker_answered() {
        assert_eq!(
            hold_line(&HoldReply {
                held: true,
                live_runs: 2,
            }),
            "runner held; 2 run(s) live\n"
        );
        assert_eq!(
            hold_line(&HoldReply {
                held: false,
                live_runs: 0,
            }),
            "runner released; 0 run(s) live\n"
        );
    }
}

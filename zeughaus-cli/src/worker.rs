//! `zh node trigger` and `zh worker hold`: a user's worker on a host, reached
//! by a routed exchange to its `Service::Worker` ([`crate::hosts`]). A
//! script, a cron entry or a webhook relay presses a node or holds the worker
//! with the client key of this machine, the same one an editor presents.
//!
//! Both are one-shot exchanges: the request half ends once written. A
//! trigger's reply is empty, and its end is the receipt: the worker has the
//! press when the command returns.

use std::path::Path;

use serde_json::json;
use zeughaus_link::route::Service;
use zeughaus_link::{
    HOLD_PATH, HoldReply, HoldRequest, MAX_HOLD_BYTES, TRIGGERS_PATH, TriggerRequest,
};

use crate::cli::HostArgs;
use crate::exit::{Answer, Failure};
use crate::hosts::{Hosts, block_on};

/// `zh node trigger`: presses node `node_id` as a button.
pub fn trigger(
    state_dir: &Path,
    on: &HostArgs,
    node_id: u64,
    payload: Option<String>,
) -> Result<Answer, Failure> {
    // A press from a script or a hook: nobody in an editor asked for the
    // run, so it is shown where every editor sees it.
    let request = TriggerRequest {
        node_id,
        payload,
        external: true,
    };
    block_on(async move {
        let (hosts, reached) = Hosts::reach(state_dir, on).await?;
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
        sent?;
        Ok(Answer::new(
            format!("triggered node {node_id}"),
            json!({ "node": node_id.to_string() }),
        ))
    })
}

/// `zh worker hold`: holds the worker, or releases it.
pub fn hold(state_dir: &Path, on: &HostArgs, held: bool) -> Result<Answer, Failure> {
    block_on(async move {
        let (hosts, reached) = Hosts::reach(state_dir, on).await?;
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
        let reply = HoldReply::decode(&answered?)
            .ok_or_else(|| Failure::no_answer("hold: malformed reply"))?;
        Ok(Answer::new(
            hold_line(&reply),
            json!({ "held": reply.held, "live_runs": reply.live_runs }),
        ))
    })
}

/// What `zh worker hold` prints.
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

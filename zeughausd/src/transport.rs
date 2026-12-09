//! The worker's small endpoints: trigger presses and the snapshot a late
//! editor reads, each one routed exchange.

use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use zeughaus_link::{MAX_TRIGGER_BYTES, Snapshot, TriggerRequest};

use crate::parked::Exchange;

/// What became of a press offered to the event loop.
#[derive(Debug, PartialEq, Eq)]
enum Intake {
    Taken,
    /// The loop has not caught up and the queue is full, so the press is gone.
    Dropped,
    /// The event loop is gone, which for this process means it is shutting
    /// down.
    Gone,
}

/// Hands one press to the event loop without ever waiting for it.
///
/// Never blocking is the whole point: a press is a moment, so a queue that
/// is full is a reason to drop one, not to hold the exchange. A peer
/// pressing in a loop therefore costs a bounded queue and a log line instead
/// of the memory of every press it ever sent.
fn offer(tx: &SyncSender<TriggerRequest>, request: TriggerRequest) -> Intake {
    match tx.try_send(request) {
        Ok(()) => Intake::Taken,
        Err(TrySendError::Full(_)) => Intake::Dropped,
        Err(TrySendError::Disconnected(_)) => Intake::Gone,
    }
}

/// One press: its request, then the end of the exchange as the receipt. The
/// editor learns that it worked by seeing the value change.
pub async fn serve_trigger(mut exchange: Exchange, tx: SyncSender<TriggerRequest>) {
    let payload = match exchange.request(MAX_TRIGGER_BYTES).await {
        Ok(payload) => payload,
        Err(e) => {
            eprintln!("[worker] unreadable trigger: {e}");
            return;
        }
    };
    let Some(request) = TriggerRequest::decode(&payload) else {
        eprintln!(
            "[worker] refused a malformed trigger ({} bytes)",
            payload.len()
        );
        return;
    };
    let node_id = request.node_id;
    match offer(&tx, request) {
        Intake::Taken => {}
        Intake::Dropped => {
            eprintln!("[worker] trigger backlog full, dropped a press for {node_id}");
        }
        Intake::Gone => return,
    }
    let _ = exchange.reply(&[]).await;
}

/// Answers with the current output set. The request carries nothing: there
/// is one snapshot and it is the whole of it.
pub async fn serve_snapshot(exchange: Exchange, snapshot: Arc<Mutex<Snapshot>>) {
    let encoded = snapshot.lock().unwrap_or_else(|e| e.into_inner()).encode();
    if let Err(e) = exchange.reply(&encoded).await {
        eprintln!("[worker] cannot write a snapshot: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(node_id: u64) -> TriggerRequest {
        TriggerRequest {
            node_id,
            payload: None,
            external: false,
        }
    }

    /// A full queue must cost a dropped press, not a stalled exchange: the
    /// event loop it feeds serves the graph and the clocks.
    #[test]
    fn a_full_trigger_queue_drops_the_press() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<TriggerRequest>(1);
        assert_eq!(offer(&tx, press(1)), Intake::Taken);
        assert_eq!(offer(&tx, press(2)), Intake::Dropped);
        // Room again once the loop took one.
        assert_eq!(rx.recv().expect("press").node_id, 1);
        assert_eq!(offer(&tx, press(3)), Intake::Taken);
    }

    /// The event loop being gone is the process shutting down, which is a
    /// different answer from a backlog.
    #[test]
    fn a_gone_event_loop_is_not_a_full_queue() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<TriggerRequest>(1);
        drop(rx);
        assert_eq!(offer(&tx, press(1)), Intake::Gone);
    }
}

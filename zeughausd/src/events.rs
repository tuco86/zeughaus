//! The worker's runtime events, as one long exchange per follower: the
//! caller names its topics, the worker writes every event of them until the
//! caller leaves.

use std::sync::Arc;

use tokio::sync::broadcast;
use zeughaus_link::frame::{read_json_frame, write_bytes_frame};
use zeughaus_link::{EventsRequest, MAX_EVENT_BYTES, RuntimeEvent, topic_of};

use crate::parked::Exchange;

/// Events a follower may fall behind by before it misses some; it then reads
/// the snapshot again, as a late joiner does.
const BACKLOG: usize = 1024;

/// The most topics one follower names.
const MAX_TOPICS: usize = 16;

/// Where the runner's events go: every follower's exchange.
#[derive(Clone)]
pub struct EventHub {
    tx: broadcast::Sender<(&'static str, Arc<Vec<u8>>)>,
}

impl Default for EventHub {
    fn default() -> EventHub {
        EventHub {
            tx: broadcast::Sender::new(BACKLOG),
        }
    }
}

impl EventHub {
    /// Hands `event` to every follower of its topic. Nobody following is no
    /// failure.
    pub fn emit(&self, event: &RuntimeEvent) {
        let _ = self.tx.send((topic_of(event), Arc::new(event.encode())));
    }

    /// One follower's exchange.
    pub async fn serve(self, exchange: Exchange) {
        let principal = exchange.principal();
        let Exchange {
            mut from, mut to, ..
        } = exchange;
        let request = match read_json_frame::<_, EventsRequest>(&mut from, MAX_EVENT_BYTES).await {
            Ok(Some(request)) if request.topics.len() <= MAX_TOPICS => request,
            Ok(_) => return,
            Err(e) => {
                eprintln!("[events] {principal}: {e}");
                return;
            }
        };
        let mut rx = self.tx.subscribe();
        let gone = Exchange::gone(from);
        tokio::pin!(gone);
        loop {
            let event = tokio::select! {
                () = &mut gone => return,
                event = rx.recv() => event,
            };
            let (topic, bytes) = match event {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    eprintln!("[events] {principal}: fell behind by {missed} events");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            };
            if !request.topics.iter().any(|t| t == topic) {
                continue;
            }
            if write_bytes_frame(&mut to, &bytes, MAX_EVENT_BYTES)
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

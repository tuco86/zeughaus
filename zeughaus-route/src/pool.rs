use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kraxn_weida::Finishing;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch};
use weida::{IncomingRequest, IncomingTransfer, TransferMeta};
use zeughaus_link::route::{self, Answer, Forward, Park, Parked, Refusal};

use crate::{ANSWER_WAIT, AbortOnDrop, Duplex, Refused};

/// The most exchanges one key may hold parked; one more is refused `Busy`.
pub const MAX_PARKED: usize = 16;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One parked exchange: its reply not yet opened, and the watch that holds
/// the backend's request half after its `Park` frame.
struct Entry {
    id: u64,
    request: Box<IncomingRequest>,
    /// Asks the watch for the request half.
    take: oneshot::Sender<oneshot::Sender<IncomingTransfer>>,
    /// Drops the entry once the backend stops waiting.
    _watch: AbortOnDrop,
}

#[derive(Default)]
struct Slot {
    entries: VecDeque<Entry>,
    last: Option<(Park, Instant)>,
}

struct State<K> {
    slots: BTreeMap<K, Slot>,
    next: u64,
}

struct Shared<K> {
    state: Mutex<State<K>>,
    /// Counts parks, for forwards that wait for one.
    parked: watch::Sender<u64>,
}

/// A key's parked exchanges, as an overview lists them.
#[derive(Clone, Debug)]
pub struct Listed<K> {
    pub key: K,
    /// The newest `Park` under the key, and when it came.
    pub park: Park,
    pub at: Instant,
    /// Exchanges parked now.
    pub parked: usize,
}

/// The exchanges backends parked at a router, by key, oldest first.
pub struct Pool<K> {
    shared: Arc<Shared<K>>,
}

impl<K> Clone for Pool<K> {
    fn clone(&self) -> Self {
        Pool {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<K: Ord + Clone + Send + 'static> Default for Pool<K> {
    fn default() -> Self {
        Pool::new()
    }
}

impl<K: Ord + Clone + Send + 'static> Pool<K> {
    pub fn new() -> Pool<K> {
        Pool {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    slots: BTreeMap::new(),
                    next: 0,
                }),
                parked: watch::Sender::new(0),
            }),
        }
    }

    /// Holds an exchange a backend parked under `key`: `from` is its request
    /// half after the `Park` frame. Past [`MAX_PARKED`] under one key the
    /// exchange is refused `Busy`. An exchange whose backend stops waiting
    /// leaves the pool.
    pub fn park(&self, key: K, request: Box<IncomingRequest>, from: IncomingTransfer, park: Park) {
        let mut state = lock(&self.shared.state);
        let slot = state.slots.entry(key.clone()).or_default();
        slot.last = Some((park, Instant::now()));
        if slot.entries.len() >= MAX_PARKED {
            drop(state);
            tokio::spawn(refuse_park(
                request,
                Refusal::Busy,
                format!("{MAX_PARKED} exchanges are parked already"),
            ));
            return;
        }
        let id = state.next;
        state.next += 1;
        let (take, taken) = oneshot::channel::<oneshot::Sender<IncomingTransfer>>();
        let weak = Arc::downgrade(&self.shared);
        let watched = key.clone();
        // A backend writes nothing between its park and the forward: a read
        // that ends (the stream ended, broke, or the backend broke the
        // protocol) means the exchange is of no use any more.
        let watch = AbortOnDrop(tokio::spawn(async move {
            let mut from = from;
            let mut byte = [0u8; 1];
            tokio::select! {
                to = taken => {
                    if let Ok(to) = to {
                        let _ = to.send(from);
                    }
                    return;
                }
                _ = from.read(&mut byte) => {}
            }
            if let Some(shared) = weak.upgrade() {
                let gone = {
                    let mut state = lock(&shared.state);
                    state.slots.get_mut(&watched).and_then(|slot| {
                        let at = slot.entries.iter().position(|e| e.id == id)?;
                        slot.entries.remove(at)
                    })
                };
                // Its own abort handle goes with it, outside the lock; the
                // task ends right after.
                drop(gone);
            }
        }));
        state
            .slots
            .get_mut(&key)
            .expect("inserted above")
            .entries
            .push_back(Entry {
                id,
                request,
                take,
                _watch: watch,
            });
        drop(state);
        self.shared.parked.send_modify(|n| *n += 1);
    }

    fn take(&self, key: &K) -> Option<Entry> {
        lock(&self.shared.state)
            .slots
            .get_mut(key)?
            .entries
            .pop_front()
    }

    /// Hands `forward` to the oldest exchange parked under `key` and
    /// returns the stream to it once its backend accepted. A parked
    /// exchange that fails on use is dropped and the next is tried; with
    /// none left, waits up to `wait` for a new park, then answers
    /// `Unreachable`. A backend's refusal is the answer.
    pub async fn forward(
        &self,
        key: &K,
        forward: Forward,
        wait: Duration,
    ) -> Result<Duplex, Refused> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut parked = self.shared.parked.subscribe();
        loop {
            parked.borrow_and_update();
            let Some(entry) = self.take(key) else {
                match tokio::time::timeout_at(deadline, parked.changed()).await {
                    Ok(Ok(())) => continue,
                    _ => {
                        return Err((
                            Refusal::Unreachable,
                            "nothing serves that address now".to_owned(),
                        ));
                    }
                }
            };
            match use_entry(entry, &forward).await {
                Some(answer) => return answer,
                None => continue,
            }
        }
    }

    /// Every key that parked since the pool started, with its newest
    /// `Park` and how many exchanges it holds now.
    pub fn listed(&self) -> Vec<Listed<K>> {
        lock(&self.shared.state)
            .slots
            .iter()
            .filter_map(|(key, slot)| {
                let (park, at) = slot.last.clone()?;
                Some(Listed {
                    key: key.clone(),
                    park,
                    at,
                    parked: slot.entries.len(),
                })
            })
            .collect()
    }

    /// How many exchanges `key` holds parked now.
    pub fn parked(&self, key: &K) -> usize {
        lock(&self.shared.state)
            .slots
            .get(key)
            .map_or(0, |s| s.entries.len())
    }
}

/// Forwards on one parked exchange: `None` when it failed and the next one
/// is to be tried, else the backend's answer.
async fn use_entry(entry: Entry, forward: &Forward) -> Option<Result<Duplex, Refused>> {
    let Entry {
        request,
        take,
        _watch: watching,
        ..
    } = entry;
    let (give, given) = oneshot::channel();
    take.send(give).ok()?;
    let mut from = given.await.ok()?;
    drop(watching);
    let to = (*request).reply(TransferMeta::default()).await.ok()?;
    let mut to = Finishing(Some(to));
    route::write(&mut to, &Parked::Forward(forward.clone()))
        .await
        .ok()?;
    let answer = tokio::time::timeout(ANSWER_WAIT, route::read::<_, Answer>(&mut from)).await;
    match answer {
        Ok(Ok(Some(Answer::Accepted))) => Some(Ok(Duplex::new(to, from))),
        Ok(Ok(Some(Answer::Refused { reason, message }))) => {
            let _ = to.shutdown().await;
            Some(Err((reason, message)))
        }
        _ => None,
    }
}

/// Refuses a park: the reply carries `Parked::Refused` and ends.
pub async fn refuse_park(request: Box<IncomingRequest>, reason: Refusal, message: String) {
    let Ok(to) = (*request).reply(TransferMeta::default()).await else {
        return;
    };
    let mut to = Finishing(Some(to));
    if route::write(&mut to, &Parked::Refused { reason, message })
        .await
        .is_ok()
    {
        let _ = to.shutdown().await;
    }
}

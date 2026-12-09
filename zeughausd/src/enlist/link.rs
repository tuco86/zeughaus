//! The connection to the CI: opened through the host's daemon, which relays
//! it to the CI as this user's runner, and opened again when it ends.
//!
//! One exchange on `/enlist` lasts as long as the connection: `Hello` out,
//! `Welcome` back, then the runner's reports one way and the CI's commands the
//! other. Frames are read by a task of their own: a frame is a length and a
//! body, and a `select!` that cancelled between the two would leave the
//! stream in the middle of a message.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use zeughaus_link::ENLIST_PATH;
use zeughaus_link::daemon::{DAEMON_RUNNER_PATH, RunnerName};
use zeughaus_link::enlist::{ENLIST_MAJOR, FromRunner, ToRunner, read_frame, write_frame};
use zeughaus_route::Duplex;

use super::{Executor, Reader, lock};

/// The first redial delay, doubled per failure up to [`MAX_DELAY`].
const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);

/// A connection that lasted this long was a working one: the next loss starts
/// the delays over.
const STABLE_UPTIME: Duration = Duration::from_secs(60);

/// Frames waiting for the connection to write them. Bounded, so a slow link
/// slows the threads that stream logs instead of growing this process.
const QUEUE: usize = 64;

/// The delay before attempt `attempt` (from 1): 1 s, doubling, at most 30 s.
fn delay(attempt: u32) -> Duration {
    FIRST_DELAY
        .saturating_mul(1u32 << attempt.saturating_sub(1).min(8))
        .min(MAX_DELAY)
}

/// The attempt number after an exchange that lasted `lasted`.
fn next_attempt(attempt: u32, lasted: Duration) -> u32 {
    if lasted >= STABLE_UPTIME {
        1
    } else {
        attempt.saturating_add(1)
    }
}

/// How an exchange ended.
struct Ended {
    cause: String,
    /// The CI turned this runner away; said as `refused`, not `lost`.
    refused: bool,
}

impl Ended {
    fn lost(cause: impl Into<String>) -> Ended {
        Ended {
            cause: cause.into(),
            refused: false,
        }
    }
}

/// A spawned half of an exchange, stopped when its owner goes away.
struct Abort(tokio::task::JoinHandle<Ended>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps the connection to the CI for as long as the process lives.
pub async fn keep(exec: Arc<Executor>) {
    let mut attempt = 0u32;
    loop {
        if attempt > 0 {
            tokio::time::sleep(delay(attempt)).await;
        }
        let started = Instant::now();
        let ended = exchange(&exec).await;
        if ended.refused {
            eprintln!("[enlist] refused: {}", ended.cause);
        } else {
            eprintln!("[enlist] lost: {}", ended.cause);
        }
        attempt = next_attempt(attempt, started.elapsed());
    }
}

/// One exchange, from the open to whatever ends it.
async fn exchange(exec: &Arc<Executor>) -> Ended {
    let Duplex {
        to: mut request,
        from: mut body,
    } = match exec.ci_exchange(ENLIST_PATH).await {
        Ok(duplex) => duplex,
        Err(e) => return Ended::lost(format!("open: {e}")),
    };
    let hello = FromRunner::Hello {
        major: ENLIST_MAJOR,
        offer: exec.offer(),
        build: zeughaus_update::manifest::own_build(),
        runs: exec.reports(),
        artifacts: exec.artifact_sets(),
        sessions: exec.session_reports(),
    };
    if let Err(e) = write_frame(&mut request, &hello).await {
        return Ended::lost(format!("hello: {e}"));
    }
    let name = match read_frame::<_, ToRunner>(&mut body).await {
        Ok(Some(ToRunner::Welcome { major, name })) if major == ENLIST_MAJOR => name,
        Ok(Some(ToRunner::Welcome { major, .. })) => {
            return Ended::lost(format!(
                "the CI speaks enlist protocol {major}, this runner {ENLIST_MAJOR}"
            ));
        }
        Ok(Some(ToRunner::Refused { message })) => {
            return Ended {
                cause: message,
                refused: true,
            };
        }
        Ok(Some(_)) => return Ended::lost("the CI answered hello with something else"),
        Ok(None) => return Ended::lost("the CI ended the exchange before it welcomed"),
        Err(e) => return Ended::lost(format!("welcome: {e}")),
    };
    // The ends the hello carried are the CI's now.
    exec.sessions_reported();
    // Every terminal of this user carries the name as ZEUGHAUS_RUNNER.
    let named: Result<(), String> = exec
        .daemon
        .call(DAEMON_RUNNER_PATH, &RunnerName { name: name.clone() })
        .await;
    if let Err(e) = named {
        eprintln!("[enlist] the daemon does not know the runner name: {e}");
    }

    let (tx, mut queue) = mpsc::channel::<FromRunner>(QUEUE);
    let generation = {
        let mut link = lock(&exec.link);
        link.generation += 1;
        link.tx = Some(tx);
        link.name = name.clone();
        link.generation
    };
    eprintln!("[enlist] connected to {} as {name}", exec.config.ci);
    let mut reader = Abort(tokio::spawn(read_commands(body, Arc::clone(exec))));
    let ended = loop {
        tokio::select! {
            message = queue.recv() => {
                let Some(message) = message else {
                    break Ended::lost("the send queue closed");
                };
                if let Err(e) = write_frame(&mut request, &message).await {
                    break Ended::lost(format!("write: {e}"));
                }
            }
            ended = &mut reader.0 => {
                break ended.unwrap_or_else(|e| Ended::lost(format!("reader: {e}")));
            }
        }
    };
    // A connection that is not this one any more must not be detached: the
    // next exchange may already have attached.
    let mut link = lock(&exec.link);
    if link.generation == generation {
        link.tx = None;
    }
    ended
}

/// Reads the CI's commands until the exchange ends.
async fn read_commands(mut body: Reader, exec: Arc<Executor>) -> Ended {
    loop {
        match read_frame::<_, ToRunner>(&mut body).await {
            Ok(Some(command)) => dispatch(&exec, command),
            Ok(None) => return Ended::lost("the CI ended the exchange"),
            Err(e) => return Ended::lost(e),
        }
    }
}

/// Acts on one command. Quick: anything that takes time runs on a thread.
fn dispatch(exec: &Arc<Executor>, command: ToRunner) {
    match command {
        ToRunner::Assign { assignment } => exec.assign(*assignment),
        ToRunner::Kill { run } => exec.kill(&run),
        ToRunner::Upload { run, transfer } => exec.upload(run, transfer),
        ToRunner::Prefetch {
            run,
            consumer,
            need,
        } => exec.prefetch(run, consumer, need),
        ToRunner::DropArtifacts { run } => exec.drop_artifacts(&run),
        ToRunner::DropPrefetch { consumer } => exec.drop_prefetch(&consumer),
        ToRunner::Forget { run } => exec.forget(&run),
        ToRunner::OpenSession { spec } => exec.open_session(*spec),
        ToRunner::CloseSession { id } => {
            let exec = Arc::clone(exec);
            std::thread::spawn(move || exec.close_session(id));
        }
        ToRunner::Welcome { .. } | ToRunner::Refused { .. } => {
            eprintln!("[enlist] the CI repeated its answer to hello; ignored");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redials_double_from_a_second_to_half_a_minute() {
        let seconds: Vec<u64> = (1..=8).map(|n| delay(n).as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn a_minute_of_uptime_starts_the_delays_over() {
        assert_eq!(next_attempt(5, Duration::from_secs(59)), 6);
        assert_eq!(next_attempt(5, Duration::from_secs(60)), 1);
    }
}

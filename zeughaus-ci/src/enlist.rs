//! The `/enlist` service: a runner's worker reaches the CI through its
//! host's daemon, is checked against `ci.toml`, and then holds one long
//! exchange on which it reports its status and receives assignments.
//!
//! The daemon opens the exchange with the host key and writes a `Via` that
//! names the user before the runner's frames: the exchange is the runner's
//! that `ci.toml` names for that host and user, and the `Welcome` tells it
//! its name. A session's report goes to the session registry, everything
//! else to the scheduler, which owns the records. A run's output never
//! comes this way: the archive follows the run's terminal.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;
use weida::{IncomingRequest, Replier, TransferMeta};
use zeughaus_link::enlist::{ENLIST_MAJOR, FromRunner, ToRunner, read_frame, write_frame};

use crate::config::{RunnerOs, Shared};
use crate::now_secs;
use crate::route::via_runner;
use crate::runners::{Connected, Runners};
use crate::scheduler::Msg;
use crate::sessions::Sessions;
use crate::transport::principal_of;

/// How long a dialled-in peer has to say who it is.
const HELLO_TIMEOUT: Duration = Duration::from_secs(30);

pub struct EnlistService {
    config: Arc<Shared>,
    runners: Arc<Runners>,
    scheduler: Sender<Msg>,
    sessions: Arc<Sessions>,
}

impl EnlistService {
    pub fn new(
        config: Arc<Shared>,
        runners: Arc<Runners>,
        scheduler: Sender<Msg>,
        sessions: Arc<Sessions>,
    ) -> EnlistService {
        EnlistService {
            config,
            runners,
            scheduler,
            sessions,
        }
    }

    /// Accepts exchanges until the replier goes away, which for this process
    /// means never.
    pub async fn accept(self: Arc<Self>, replier: Replier) {
        loop {
            match replier.accept().await {
                Ok(request) => {
                    let service = Arc::clone(&self);
                    tokio::spawn(async move { service.exchange(request).await });
                }
                Err(e) => {
                    eprintln!("[ci] stopped accepting runners: {e}");
                    return;
                }
            }
        }
    }

    /// One runner's exchange, from its via and hello to its end.
    async fn exchange(&self, mut request: IncomingRequest) {
        let principal = principal_of(request.meta());
        let mut body = request.take_body();
        let canceled = request.canceled();
        let config = self.config.get();
        let name = match via_runner(&config, principal.as_deref(), &mut body).await {
            Ok(name) => name,
            Err(e) => {
                eprintln!("[ci] refused an enlist exchange: {e}");
                if let Ok(reply) = request.reply(TransferMeta::default()).await {
                    refuse(reply, &e).await;
                }
                return;
            }
        };
        let first = tokio::time::timeout(HELLO_TIMEOUT, read_frame::<_, FromRunner>(&mut body))
            .await
            .map_err(|_| "no hello".to_owned())
            .and_then(|read| read);
        let hello = match first {
            Ok(Some(hello)) => hello,
            Ok(None) => return,
            Err(e) => {
                eprintln!("[ci] {name}: unreadable hello: {e}");
                request.refuse(weida::ErrorCode::Rejected).await;
                return;
            }
        };
        let mut reply = match request.reply(TransferMeta::default()).await {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("[ci] cannot open the reply half to runner {name}: {e}");
                return;
            }
        };

        let FromRunner::Hello {
            major,
            offer,
            build,
            runs,
            artifacts,
            sessions: reports,
        } = hello
        else {
            refuse(reply, "the first frame must be a hello").await;
            return;
        };
        if major != ENLIST_MAJOR {
            refuse(reply, &format!("protocol {major} is not {ENLIST_MAJOR}")).await;
            return;
        }
        // The jobs placed on a runner are scripts for the host ci.toml says
        // it has; a runner on another one would run none of them.
        let windows = config.runner_os(&name) == RunnerOs::Windows;
        if windows != (offer.os == "windows") {
            let configured = if windows { "windows" } else { "unix" };
            eprintln!(
                "[ci] refused {name}: ci.toml says os = {configured}, it runs on {}",
                offer.os
            );
            refuse(
                reply,
                &format!(
                    "ci.toml says os = {configured}, this runner runs on {}",
                    offer.os
                ),
            )
            .await;
            return;
        }

        let welcome = ToRunner::Welcome {
            major: ENLIST_MAJOR,
            name: name.clone(),
        };
        if let Err(e) = write_frame(&mut reply, &welcome).await {
            eprintln!("[ci] cannot welcome {name}: {e}");
            return;
        }
        let (tx, mut rx) = unbounded_channel::<ToRunner>();
        let id = self.runners.insert(
            &name,
            Connected {
                tx,
                offer,
                build,
                machines: Default::default(),
                since: now_secs(),
            },
        );
        eprintln!("[ci] runner {name} enlisted");
        let _ = self.scheduler.send(Msg::RunnerHello {
            name: name.clone(),
            runs,
            artifacts,
        });
        {
            let sessions = Arc::clone(&self.sessions);
            let name = name.clone();
            let _ = tokio::task::spawn_blocking(move || {
                sessions.resync(&name, &reports, now_secs());
            })
            .await;
        }

        let mut reader = tokio::spawn(read_runner(
            body,
            name.clone(),
            self.scheduler.clone(),
            Arc::clone(&self.sessions),
        ));
        let mut canceled = std::pin::pin!(canceled);
        let cause = loop {
            tokio::select! {
                () = &mut canceled => break "the runner closed the exchange".to_owned(),
                ended = &mut reader => {
                    break match ended {
                        Ok(Ok(())) => "the runner ended the exchange".to_owned(),
                        Ok(Err(e)) => e,
                        Err(e) => format!("the reader failed: {e}"),
                    };
                }
                message = rx.recv() => {
                    // Closed: a newer connection of this runner replaced this one.
                    let Some(message) = message else {
                        break "replaced by a newer connection".to_owned();
                    };
                    if let Err(e) = write_frame(&mut reply, &message).await {
                        break e;
                    }
                }
            }
        };
        reader.abort();
        let _ = reply.finish();
        eprintln!("[ci] runner {name} gone: {cause}");
        if self.runners.remove(&name, id) {
            let _ = self.scheduler.send(Msg::RunnerGone { name });
        }
    }
}

async fn refuse(mut reply: weida::OutgoingTransfer, message: &str) {
    let refused = ToRunner::Refused {
        message: message.to_owned(),
    };
    let _ = write_frame(&mut reply, &refused).await;
    let _ = reply.finish();
}

/// Reads a runner's frames until its end: a session's report goes to the
/// sessions, everything else to the scheduler. An `Err` ends the exchange.
async fn read_runner(
    mut body: weida::IncomingTransfer,
    name: String,
    scheduler: Sender<Msg>,
    sessions: Arc<Sessions>,
) -> Result<(), String> {
    loop {
        let Some(message) = read_frame::<_, FromRunner>(&mut body).await? else {
            return Ok(());
        };
        match message {
            FromRunner::Hello { .. } => return Err("a second hello".to_owned()),
            message @ (FromRunner::SessionOpened { .. }
            | FromRunner::SessionFailed { .. }
            | FromRunner::SessionEnded { .. }) => {
                let sessions = Arc::clone(&sessions);
                let name = name.clone();
                tokio::task::spawn_blocking(move || {
                    sessions.on_runner(&name, message, now_secs());
                })
                .await
                .map_err(|e| format!("the sessions failed: {e}"))?;
            }
            other => {
                if scheduler
                    .send(Msg::FromRunner {
                        name: name.clone(),
                        message: other,
                    })
                    .is_err()
                {
                    return Err("the scheduler is gone".to_owned());
                }
            }
        }
    }
}

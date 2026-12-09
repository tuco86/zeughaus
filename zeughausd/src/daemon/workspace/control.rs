//! The control exchange of a user's workspace: one per editor, long-lived,
//! on [`WORKSPACE_PATH`](super::WORKSPACE_PATH).
//!
//! It opens with `ControlAttach`, answered with `ControlAttached`: the
//! hello, the whole topology and no terminal heads (a terminal is a kraxn
//! session its viewers join on their own). Then `Command`s go up, and
//! `CommandReply`s and a fresh `WorkspaceSnapshot` per new revision come
//! down. A command resent after a redial is answered from the replies
//! remembered for its client, not applied twice. A client with view access
//! gets every snapshot, and every command it sends is refused.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use zeughaus_link::route::Access;
use zeughaus_mux::{
    ClientHello, ClientInstanceId, CommandOutcome, CommandReply, ControlAttach, ControlAttached,
    ErrorCode, MAJOR, MINOR, Message, RequestId, RunnerIncarnation, ServerHello, TopologyCommand,
    WireError, WorkspaceSnapshot,
};
use zeughaus_route::Duplex;

use super::frames::{ReadError, read_frame, write_frame};

/// Replies remembered per client, for a command resent after a redial.
const REMEMBERED_REPLIES: usize = 64;

/// Clients remembered at once. Past it the one detached longest is
/// forgotten; an attach is refused only while that many are attached.
const MAX_CLIENTS: usize = 64;

/// Frames read ahead of the command being applied.
const READ_AHEAD: usize = 4;

/// Why a command of a client with view access is refused.
const VIEW_ONLY: &str = "this key may view the workspace, not change it";

/// The workspace a control exchange serves.
pub trait Control: Send + Sync + 'static {
    /// Whose workspace it is: a client learns from `ServerHello.principal`
    /// which user its link to the host reaches.
    fn owner(&self) -> &str;
    fn incarnation(&self) -> RunnerIncarnation;
    /// The profiles a terminal may be created from, by id and label.
    fn profiles(&self) -> Vec<(u32, String)>;
    fn snapshot(&self) -> WorkspaceSnapshot;
    /// Changes with every new revision.
    fn revisions(&self) -> watch::Receiver<u64>;
    /// Applies a command of a client with control access.
    fn command(
        self: Arc<Self>,
        command: TopologyCommand,
    ) -> impl Future<Output = CommandOutcome> + Send + 'static;
}

/// The clients of a workspace whose replies are remembered, by instance.
#[derive(Default)]
pub struct Clients {
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    clients: HashMap<ClientInstanceId, Client>,
    /// Counts attaches and detaches: the client detached longest has the
    /// lowest `seen`.
    tick: u64,
}

struct Client {
    /// Who presented the instance first. An instance id is not a
    /// credential: another principal presenting it is refused rather than
    /// handed its replies.
    principal: String,
    replies: BTreeMap<RequestId, CommandOutcome>,
    /// Its control exchanges open now.
    attached: usize,
    /// The tick of its last attach or detach.
    seen: u64,
}

impl Clients {
    fn lock(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attach(&self, client: ClientInstanceId, principal: &str) -> Result<(), WireError> {
        let mut table = self.lock();
        table.tick += 1;
        let tick = table.tick;
        if let Some(known) = table.clients.get_mut(&client) {
            if known.principal != principal {
                return Err(WireError {
                    code: ErrorCode::Unauthorized,
                    message: "client instance belongs to another principal".to_owned(),
                });
            }
            known.attached += 1;
            known.seen = tick;
            return Ok(());
        }
        if table.clients.len() >= MAX_CLIENTS {
            let longest = table
                .clients
                .iter()
                .filter(|(_, known)| known.attached == 0)
                .min_by_key(|(_, known)| known.seen)
                .map(|(id, _)| *id);
            let Some(longest) = longest else {
                return Err(WireError {
                    code: ErrorCode::Limit,
                    message: format!("{MAX_CLIENTS} clients attached already"),
                });
            };
            table.clients.remove(&longest);
        }
        table.clients.insert(
            client,
            Client {
                principal: principal.to_owned(),
                replies: BTreeMap::new(),
                attached: 1,
                seen: tick,
            },
        );
        Ok(())
    }

    fn detach(&self, client: ClientInstanceId) {
        let mut table = self.lock();
        table.tick += 1;
        let tick = table.tick;
        if let Some(known) = table.clients.get_mut(&client) {
            known.attached = known.attached.saturating_sub(1);
            known.seen = tick;
        }
    }

    fn replied(&self, client: ClientInstanceId, request: RequestId) -> Option<CommandOutcome> {
        self.lock()
            .clients
            .get(&client)?
            .replies
            .get(&request)
            .cloned()
    }

    fn remember(&self, client: ClientInstanceId, request: RequestId, outcome: &CommandOutcome) {
        if let Some(known) = self.lock().clients.get_mut(&client) {
            known.replies.insert(request, outcome.clone());
            while known.replies.len() > REMEMBERED_REPLIES {
                known.replies.pop_first();
            }
        }
    }
}

/// Serves one control exchange with `access`. `principal` is the caller,
/// whose clients' replies are remembered under it and who logs name.
pub async fn serve<C: Control>(
    control: &Arc<C>,
    clients: &Clients,
    principal: &str,
    access: Access,
    stream: Duplex,
) {
    let Duplex { mut to, mut from } = stream;
    let outcome = match read_frame(&mut from).await {
        Ok((_, Message::ControlAttach(attach))) => {
            attached(control, clients, principal, access, attach, from, &mut to).await
        }
        Ok((_, other)) => Err(protocol(format!(
            "{:?} opens no exchange on the workspace",
            other.kind()
        ))),
        Err(ReadError::Ended) => Ok(()),
        Err(e) => {
            eprintln!("[workspace] {principal}: unreadable first frame: {e}");
            Err(protocol(e.to_string()))
        }
    };
    if let Err(error) = outcome {
        // Best effort: the peer may be gone, and then nobody is told.
        let _ = write_frame(&mut to, &Message::Error(error), 0).await;
    }
    let _ = to.shutdown().await;
}

async fn attached<C: Control>(
    control: &Arc<C>,
    clients: &Clients,
    principal: &str,
    access: Access,
    attach: ControlAttach,
    from: Box<dyn AsyncRead + Send + Unpin>,
    to: &mut (impl AsyncWrite + Unpin),
) -> Result<(), WireError> {
    let hello = attach.hello;
    if hello.major != MAJOR {
        return Err(WireError {
            code: ErrorCode::Version,
            message: format!("protocol {} is not {MAJOR}", hello.major),
        });
    }
    clients.attach(hello.client, principal)?;
    let result = exchange(control, clients, access, &hello, from, to).await;
    clients.detach(hello.client);
    result
}

/// The attached exchange: the first paint, then commands up and replies
/// and snapshots down until the client ends its half.
async fn exchange<C: Control>(
    control: &Arc<C>,
    clients: &Clients,
    access: Access,
    hello: &ClientHello,
    mut from: Box<dyn AsyncRead + Send + Unpin>,
    to: &mut (impl AsyncWrite + Unpin),
) -> Result<(), WireError> {
    let mut revisions = control.revisions();
    revisions.borrow_and_update();
    let workspace = control.snapshot();
    let mut sent = workspace.revision;
    let attached = ControlAttached {
        hello: ServerHello {
            major: MAJOR,
            // The lower of the two minors.
            minor: hello.minor.min(MINOR),
            incarnation: control.incarnation(),
            capabilities: Vec::new(),
            principal: control.owner().to_owned(),
            profiles: control.profiles(),
        },
        workspace,
        heads: Vec::new(),
    };
    write_frame(to, &Message::ControlAttached(attached), 0)
        .await
        .map_err(protocol)?;

    // Frames are read apart from the loop that answers them: a read cut
    // short by a new revision would lose the part of a frame it had read.
    let (frames_tx, mut frames) = mpsc::channel(READ_AHEAD);
    let reading = async {
        loop {
            let frame = read_frame(&mut from).await;
            let end = frame.is_err();
            if frames_tx.send(frame).await.is_err() || end {
                break;
            }
        }
        std::future::pending::<Result<(), WireError>>().await
    };
    let serving = async {
        loop {
            tokio::select! {
                changed = revisions.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let current = *revisions.borrow_and_update();
                    if current > sent {
                        let snapshot = control.snapshot();
                        sent = snapshot.revision;
                        write_frame(to, &Message::WorkspaceSnapshot(snapshot), 0)
                            .await
                            .map_err(protocol)?;
                    }
                }
                frame = frames.recv() => {
                    let command = match frame {
                        Some(Ok((_, Message::Command(command)))) => command,
                        Some(Ok((_, other))) => {
                            return Err(protocol(format!(
                                "{:?} on a control exchange",
                                other.kind()
                            )));
                        }
                        Some(Err(ReadError::Codec(e))) => return Err(protocol(e.to_string())),
                        Some(Err(ReadError::Ended | ReadError::Io(_))) | None => return Ok(()),
                    };
                    let outcome = match access {
                        Access::View => CommandOutcome::Refused {
                            reason: VIEW_ONLY.to_owned(),
                        },
                        Access::Control => match clients.replied(hello.client, command.request) {
                            Some(outcome) => outcome,
                            None => {
                                let outcome = Arc::clone(control).command(command.command).await;
                                clients.remember(hello.client, command.request, &outcome);
                                outcome
                            }
                        },
                    };
                    let reply = Message::CommandReply(CommandReply {
                        request: command.request,
                        outcome,
                    });
                    write_frame(to, &reply, command.request.0)
                        .await
                        .map_err(protocol)?;
                }
            }
        }
    };
    tokio::select! {
        result = serving => result,
        result = reading => result,
    }
}

fn protocol(message: String) -> WireError {
    WireError {
        code: ErrorCode::Protocol,
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
    use zeughaus_mux::Command;

    use super::super::Workspace;
    use super::*;

    /// A workspace whose commands count themselves.
    struct Counting {
        revision: watch::Sender<u64>,
        applied: AtomicU64,
    }

    impl Control for Counting {
        fn owner(&self) -> &str {
            "hannes"
        }

        fn incarnation(&self) -> RunnerIncarnation {
            RunnerIncarnation::from_bytes([3; 16])
        }

        fn profiles(&self) -> Vec<(u32, String)> {
            vec![(0, "Shell".to_owned())]
        }

        fn snapshot(&self) -> WorkspaceSnapshot {
            Workspace::new(self.incarnation()).snapshot(&|_| None, &|_| None)
        }

        fn revisions(&self) -> watch::Receiver<u64> {
            self.revision.subscribe()
        }

        async fn command(self: Arc<Self>, _command: TopologyCommand) -> CommandOutcome {
            CommandOutcome::Applied {
                revision: self.applied.fetch_add(1, Ordering::SeqCst) + 2,
            }
        }
    }

    fn counting() -> Arc<Counting> {
        Arc::new(Counting {
            revision: watch::Sender::new(1),
            applied: AtomicU64::new(0),
        })
    }

    /// An editor's end of a control exchange, in memory.
    struct Editor {
        to: WriteHalf<DuplexStream>,
        from: ReadHalf<DuplexStream>,
    }

    impl Editor {
        fn start(
            control: &Arc<Counting>,
            clients: &Arc<Clients>,
            principal: &'static str,
            access: Access,
        ) -> Editor {
            let (near, far) = tokio::io::duplex(64 << 10);
            let (far_from, far_to) = tokio::io::split(far);
            let (from, to) = tokio::io::split(near);
            let (control, clients) = (Arc::clone(control), Arc::clone(clients));
            tokio::spawn(async move {
                let stream = Duplex::new(far_to, far_from);
                serve(&control, &clients, principal, access, stream).await;
            });
            Editor { to, from }
        }

        async fn send(&mut self, message: Message) {
            write_frame(&mut self.to, &message, 0).await.expect("sent");
        }

        async fn next(&mut self) -> Message {
            read_frame(&mut self.from).await.expect("a frame").1
        }

        /// Attaches as instance `client`; the hello that answers.
        async fn attach(&mut self, client: u8) -> ServerHello {
            self.send(Message::ControlAttach(ControlAttach {
                hello: ClientHello {
                    major: MAJOR,
                    minor: MINOR,
                    client: ClientInstanceId::from_bytes([client; 16]),
                    capabilities: Vec::new(),
                    known_incarnation: None,
                    known_revision: None,
                },
            }))
            .await;
            match self.next().await {
                Message::ControlAttached(attached) => {
                    assert!(
                        attached.heads.is_empty(),
                        "terminals are viewed on their own"
                    );
                    attached.hello
                }
                other => panic!("not attached: {other:?}"),
            }
        }

        async fn command(&mut self, request: u64) -> CommandOutcome {
            self.send(Message::Command(Command {
                request: RequestId(request),
                command: TopologyCommand::OpenGraph { graph: 7 },
            }))
            .await;
            match self.next().await {
                Message::CommandReply(reply) => {
                    assert_eq!(reply.request, RequestId(request));
                    reply.outcome
                }
                other => panic!("no reply: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_viewer_follows_the_workspace_and_changes_nothing() {
        let control = counting();
        let clients = Arc::new(Clients::default());
        let mut editor = Editor::start(&control, &clients, "sha256:ed", Access::View);
        let hello = editor.attach(1).await;
        assert_eq!(
            hello.principal, "hannes",
            "the hello names the user, not the key"
        );
        assert_eq!(hello.profiles, [(0, "Shell".to_owned())]);
        assert_eq!(
            editor.command(1).await,
            CommandOutcome::Refused {
                reason: VIEW_ONLY.to_owned()
            }
        );
        assert_eq!(control.applied.load(Ordering::SeqCst), 0);
        control.revision.send_replace(2);
        assert!(matches!(editor.next().await, Message::WorkspaceSnapshot(_)));
    }

    #[tokio::test]
    async fn a_command_resent_after_a_redial_applies_once() {
        let control = counting();
        let clients = Arc::new(Clients::default());
        let mut first = Editor::start(&control, &clients, "sha256:ed", Access::Control);
        first.attach(1).await;
        assert_eq!(
            first.command(7).await,
            CommandOutcome::Applied { revision: 2 }
        );
        drop(first);

        let mut again = Editor::start(&control, &clients, "sha256:ed", Access::Control);
        again.attach(1).await;
        assert_eq!(
            again.command(7).await,
            CommandOutcome::Applied { revision: 2 },
            "answered from the reply remembered"
        );
        assert_eq!(
            again.command(8).await,
            CommandOutcome::Applied { revision: 3 }
        );
        assert_eq!(control.applied.load(Ordering::SeqCst), 2);

        let mut other = Editor::start(&control, &clients, "sha256:other", Access::Control);
        other
            .send(Message::ControlAttach(ControlAttach {
                hello: ClientHello {
                    major: MAJOR,
                    minor: MINOR,
                    client: ClientInstanceId::from_bytes([1; 16]),
                    capabilities: Vec::new(),
                    known_incarnation: None,
                    known_revision: None,
                },
            }))
            .await;
        assert!(matches!(
            other.next().await,
            Message::Error(WireError {
                code: ErrorCode::Unauthorized,
                ..
            })
        ));
    }
}

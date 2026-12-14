//! The exchanges `zh` has with the CI: a JSON question on `/ci`, a manual
//! run's upload on `/manual` and a state download on `/state`.
//!
//! The CI is reached the way an editor reaches it: the pinned URL names its
//! fingerprint, and this machine's client key is what the CI admits. One
//! weida runtime and one connected requester per path are made on first use
//! and kept, so a poll every two seconds reuses a connection; a requester
//! whose exchange failed is dropped and dialled again by the next call,
//! because weida does not redial an address it gave up on. Every wait is
//! bounded, so a CI that does not answer is an error and not a call that
//! never returns.
//!
//! Every error is classified here: a CI that is not configured, cannot be
//! reached or does not answer is [`Exit::NoAnswer`], the CI's own refusal of
//! a question ([`CiReply::Error`]) a failure of the command.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Mutex;
use weida::{
    ClientTls, EndpointAddr, Identity, Limits, Network, OutgoingTransfer, ReplyStream, Requester,
    Runtime, RuntimeConfig, TransferMeta, Trust,
};
use zeughaus_link::ci::StateDownload;
use zeughaus_link::enlist::{
    ArtifactReply, BlobHead, MAX_ARTIFACT_BYTES, MAX_MANIFEST_BYTES, SetEntry, SetManifest,
    read_frame, write_frame,
};
use zeughaus_link::manual::{RunReply, RunUpload};
use zeughaus_link::{
    CI_PATH, CiReply, CiRequest, MANUAL_PATH, MAX_CI_REPLY_BYTES, STATE_PATH, credentials,
};

use crate::exit::{Exit, Failure};

/// How long a first dial may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a question on `/ci` may take.
const CI_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a question that waits on the CI's model may take.
const MODEL_TIMEOUT: Duration = Duration::from_secs(150);

/// The QUIC idle timeout of this client's connections, and the keep-alive
/// that holds a healthy one open. A CI that was killed sends no close, and
/// the one started in its place cannot reset the old connection, so only
/// the idle timeout notices; at weida's default of 30 s that raced
/// [`CI_TIMEOUT`]. At 6 s a question on a dead connection fails soon and is
/// asked again on a new one.
const IDLE_TIMEOUT: Duration = Duration::from_secs(6);
const KEEP_ALIVE: Duration = Duration::from_secs(2);

/// How long the CI may take to answer an upload once all of it was sent. It
/// waits up to 30 s for its scheduler to number the pipeline.
const MANUAL_REPLY_TIMEOUT: Duration = Duration::from_secs(90);

/// How long to look for the CI's refusal after an upload broke off: a CI
/// that refuses a request says why and stops reading.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Bytes read from a bundle and written to the exchange at a time.
const CHUNK: usize = 1 << 20;

/// The CI to talk to: its pinned URL and the identity to present.
pub struct Link {
    url: String,
    tls: ClientTls,
}

/// The part of the editor's `zeughaus.toml` this process reads. Not strict:
/// the file is the editor's, and holds what it needs besides.
#[derive(Deserialize)]
struct EditorFile {
    #[serde(default)]
    ci: Vec<String>,
}

/// The part of the worker's `enlist.toml` this process reads: the CI the
/// worker enlists into. Not strict: the file is the worker's, which checks
/// it.
#[derive(Deserialize)]
struct EnlistFile {
    ci: Option<String>,
}

impl Link {
    /// The CI is `ci`, else `$ZEUGHAUS_CI` (an agent session's), else the
    /// first of `ci = [..]` in the state directory's `zeughaus.toml`, else
    /// the `ci` of its `enlist.toml`; the identity is the state directory's
    /// `client.pem`.
    pub fn resolve(ci: Option<String>, state_dir: &Path) -> Result<Link, String> {
        let from_env = std::env::var("ZEUGHAUS_CI")
            .ok()
            .filter(|url| !url.is_empty());
        Link::resolve_given(ci.or(from_env), state_dir)
    }

    /// [`Link::resolve`] without the environment: a CI job's own
    /// `ZEUGHAUS_CI` must not reach a test.
    pub(crate) fn resolve_given(ci: Option<String>, state_dir: &Path) -> Result<Link, String> {
        let config = state_dir.join("zeughaus.toml");
        let url = match ci {
            Some(url) => url,
            None => match read_toml::<EditorFile>(&config)?
                .and_then(|file| file.ci.into_iter().next())
            {
                Some(url) => url,
                None => read_toml::<EnlistFile>(&state_dir.join("enlist.toml"))?
                    .and_then(|file| file.ci)
                    .ok_or_else(|| {
                        format!("no CI configured: add ci = [..] to {}", config.display())
                    })?,
            },
        };
        let addr =
            EndpointAddr::parse(&url).map_err(|e| format!("the CI URL {url} is not valid: {e}"))?;
        if addr.peer.is_none() {
            return Err(format!(
                "the CI URL {url} names no fingerprint (weida://sha256:<fp>@host:port/): a CI \
                 that is not pinned could be anyone"
            ));
        }
        let identity = credentials::client_identity(state_dir)?;
        Ok(Link::new(url, identity))
    }

    /// The CI at `url`, dialled under `identity`.
    pub(crate) fn new(url: String, identity: Identity) -> Link {
        Link {
            url,
            tls: ClientTls::new(Trust::by_address()).with_identity(identity),
        }
    }

    /// The URL the link dials, for a test of which one was chosen.
    #[cfg(test)]
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// The TOML file at `path`; `None` when there is none.
fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The URL of `path` on the CI's root URL.
fn url_of(root: &str, path: &str) -> Result<String, String> {
    let mut addr = EndpointAddr::parse(root).map_err(|e| format!("CI {root}: {e}"))?;
    addr.path = path.to_owned();
    Ok(addr.to_string())
}

/// What is built on first use.
#[derive(Default)]
struct State {
    runtime: Option<Runtime>,
    requesters: HashMap<&'static str, Arc<Requester>>,
}

pub struct Client {
    link: Result<Link, String>,
    network: Network,
    state: Mutex<State>,
}

impl Client {
    /// A client that dials nothing until a call is made. An `Err` link is why
    /// no call can be: every call returns it.
    pub fn new(link: Result<Link, String>) -> Client {
        Client::with_network(link, Network::default())
    }

    /// [`Client::new`] with its connections on `network`.
    pub fn with_network(link: Result<Link, String>, network: Network) -> Client {
        Client {
            link,
            network,
            state: Mutex::new(State::default()),
        }
    }

    /// Whether there is a CI to talk to, for a caller that is about to do
    /// work a missing CI would waste.
    pub fn configured(&self) -> Result<(), Failure> {
        self.link
            .as_ref()
            .map(|_| ())
            .map_err(|e| Failure::no_answer(e.clone()))
    }

    /// Asks the CI one question. The CI's own refusal is the error. A
    /// question that only reads is asked once more on a fresh connection when
    /// the first exchange broke off, which is what a CI restart looks like
    /// from here; one that changes state is not, because the CI may have
    /// taken it.
    pub async fn ci(&self, request: CiRequest) -> Result<CiReply, Failure> {
        let encoded = match self.ask_once(&request).await {
            Err(Asked::Transport(_)) if retries(&request) => self.ask_once(&request).await,
            first => first,
        }
        .map_err(|asked| match asked {
            Asked::Unreachable(e) | Asked::Transport(e) | Asked::Timeout(e) => {
                Failure::no_answer(e)
            }
        })?;
        match CiReply::decode(&encoded) {
            Some(CiReply::Error { message }) => Err(Failure::failed(message)),
            Some(reply) => Ok(reply),
            None => Err(Failure::no_answer("ci: malformed reply")),
        }
    }

    /// One exchange on `/ci`. A failed one drops the requester, so the next
    /// call dials again.
    async fn ask_once(&self, request: &CiRequest) -> Result<Vec<u8>, Asked> {
        let (requester, _) = self
            .requester(CI_PATH)
            .await
            .map_err(|e| Asked::Unreachable(e.message))?;
        let exchange = async {
            let reply = requester
                .request(&request.encode())
                .await
                .map_err(|e| format!("ci: {e}"))?;
            reply
                .collect(MAX_CI_REPLY_BYTES)
                .await
                .map_err(|e| format!("ci: {e}"))
        };
        let limit = match request {
            CiRequest::Reevaluate { .. } | CiRequest::Advise { .. } => MODEL_TIMEOUT,
            _ => CI_TIMEOUT,
        };
        match tokio::time::timeout(limit, exchange).await {
            Ok(Ok(encoded)) => Ok(encoded),
            Ok(Err(e)) => {
                self.forget(CI_PATH).await;
                Err(Asked::Transport(e))
            }
            Err(_) => {
                self.forget(CI_PATH).await;
                Err(Asked::Timeout(format!(
                    "ci: no answer within {} s",
                    limit.as_secs()
                )))
            }
        }
    }

    /// Uploads a snapshot: the frame, then `bundles` in order, then waits for
    /// the CI to say what became of it.
    pub async fn manual_upload(
        &self,
        upload: &RunUpload,
        bundles: &[PathBuf],
    ) -> Result<RunReply, Failure> {
        let (requester, url) = self.requester(MANUAL_PATH).await?;
        let reply = exchange(&requester, upload, bundles)
            .await
            .map_err(|e| Failure::no_answer(format!("upload to {url}: {e}")));
        if reply.is_err() {
            self.forget(MANUAL_PATH).await;
        }
        reply
    }

    /// Downloads a version of a job state store into `dest`, which must not
    /// hold anything yet. Answers its files and bytes.
    pub async fn state_download(
        &self,
        request: &StateDownload,
        dest: &Path,
    ) -> Result<(u64, u64), Failure> {
        let occupied = std::fs::read_dir(dest).is_ok_and(|mut dir| dir.next().is_some());
        if occupied {
            return Err(Failure::failed(format!("{} is not empty", dest.display())));
        }
        let (requester, url) = self.requester(STATE_PATH).await?;
        let got = download(&requester, request, dest)
            .await
            .map_err(|e| Failure::no_answer(format!("download from {url}: {e}")));
        if got.is_err() {
            self.forget(STATE_PATH).await;
        }
        got
    }

    /// A requester connected to the CI's `path` and the runtime it dials
    /// on, for an exchange the caller speaks itself: a kraxn view of a log
    /// the CI archived.
    pub async fn stream(&self, path: &'static str) -> Result<(Runtime, Arc<Requester>), Failure> {
        let (requester, _) = self.requester(path).await?;
        let runtime = self
            .state
            .lock()
            .await
            .runtime
            .clone()
            .ok_or_else(|| Failure::no_answer("the CI's runtime is gone"))?;
        Ok((runtime, requester))
    }

    /// Closes the connections this client opened, so the CI sees it leave.
    pub async fn shutdown(&self) {
        let mut state = self.state.lock().await;
        state.requesters.clear();
        if let Some(runtime) = state.runtime.take() {
            runtime.shutdown().await;
        }
    }

    /// The connected requester for `path`, made now if there is none.
    async fn requester(&self, path: &'static str) -> Result<(Arc<Requester>, String), Failure> {
        let link = self
            .link
            .as_ref()
            .map_err(|e| Failure::no_answer(e.clone()))?;
        let url = url_of(&link.url, path).map_err(Failure::no_answer)?;
        // Held across the dial: two calls that both find nothing would dial
        // twice.
        let mut state = self.state.lock().await;
        if let Some(requester) = state.requesters.get(path) {
            return Ok((Arc::clone(requester), url));
        }
        let runtime = match &state.runtime {
            Some(runtime) => runtime.clone(),
            None => {
                let config = RuntimeConfig {
                    limits: Limits {
                        keep_alive: KEEP_ALIVE,
                        idle_timeout: IDLE_TIMEOUT,
                        ..Limits::default()
                    },
                    network: self.network.clone(),
                    ..RuntimeConfig::default()
                };
                let runtime = Runtime::new(config)
                    .map_err(|e| Failure::new(Exit::Failed, format!("weida: {e}")))?;
                state.runtime = Some(runtime.clone());
                runtime
            }
        };
        let requester = runtime.requester(link.tls.clone());
        match tokio::time::timeout(CONNECT_TIMEOUT, requester.connect(&url)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(Failure::no_answer(format!("connect {url}: {e}"))),
            Err(_) => {
                return Err(Failure::no_answer(format!(
                    "connect {url}: no answer within {} s",
                    CONNECT_TIMEOUT.as_secs()
                )));
            }
        }
        let requester = Arc::new(requester);
        state.requesters.insert(path, Arc::clone(&requester));
        Ok((requester, url))
    }

    async fn forget(&self, path: &'static str) {
        self.state.lock().await.requesters.remove(path);
    }
}

/// Why one exchange on `/ci` has no answer.
enum Asked {
    /// No connection could be made: a second dial right away fares no
    /// better.
    Unreachable(String),
    /// An exchange on a connection broke off.
    Transport(String),
    /// The CI took longer than [`CI_TIMEOUT`]: asking again would double the
    /// wait.
    Timeout(String),
}

/// Whether `request` may be asked again after a broken exchange: only a
/// question that changes nothing. No `_` arm, so a new request decides.
fn retries(request: &CiRequest) -> bool {
    match request {
        CiRequest::Overview
        | CiRequest::Pipelines { .. }
        | CiRequest::Pipeline { .. }
        | CiRequest::Find { .. }
        | CiRequest::Log { .. }
        | CiRequest::Timing { .. }
        | CiRequest::Repo { .. }
        | CiRequest::Docs { .. }
        | CiRequest::Doc { .. }
        | CiRequest::Session { .. }
        | CiRequest::Responsible { .. }
        | CiRequest::States { .. }
        // A renewal repeated is harmless.
        | CiRequest::AskPoll { .. }
        // The token in memory: a renewal it may trigger is not repeated.
        | CiRequest::ClaudeToken => true,
        CiRequest::OpenTranscript { .. }
        | CiRequest::CloseTranscript { .. }
        | CiRequest::Rerun { .. }
        | CiRequest::Queue { .. }
        | CiRequest::Cancel { .. }
        | CiRequest::DocCreate { .. }
        | CiRequest::DocState { .. }
        | CiRequest::DocDone { .. }
        | CiRequest::DocDelete { .. }
        | CiRequest::DocRunsOn { .. }
        | CiRequest::DocEdit { .. }
        | CiRequest::DocAutoApprove { .. }
        | CiRequest::DocRefine { .. }
        | CiRequest::DocComment { .. }
        | CiRequest::PlanWrite { .. }
        | CiRequest::QueuePaused { .. }
        | CiRequest::OpenSession { .. }
        | CiRequest::CloseSession { .. }
        | CiRequest::Claim { .. }
        | CiRequest::ClaimRenew { .. }
        | CiRequest::ClaimRelease { .. }
        | CiRequest::StateDelete { .. }
        | CiRequest::ClaudeStart
        | CiRequest::ClaudeFinish { .. }
        | CiRequest::Onboard { .. }
        | CiRequest::AskPost { .. }
        | CiRequest::AskAnswer { .. }
        | CiRequest::AskClose { .. }
        // Each answer that is not kept costs a model call.
        | CiRequest::Advise { .. }
        | CiRequest::Reevaluate { .. } => false,
    }
}

/// One `/manual` exchange.
async fn exchange(
    requester: &Requester,
    upload: &RunUpload,
    bundles: &[PathBuf],
) -> Result<RunReply, String> {
    // With every connection down weida waits for a redial, which may be long.
    let (mut out, reply) =
        tokio::time::timeout(CONNECT_TIMEOUT, requester.open(TransferMeta::default()))
            .await
            .map_err(|_| format!("open: no connection within {} s", CONNECT_TIMEOUT.as_secs()))?
            .map_err(|e| format!("open: {e}"))?;
    if let Err(e) = send(&mut out, upload, bundles).await {
        // A CI that refuses the upload answers and stops reading, which
        // breaks the stream under the writer. Its answer says why.
        let refusal = tokio::time::timeout(REFUSAL_TIMEOUT, read_reply(reply)).await;
        return match refusal {
            Ok(Ok(refused @ RunReply::Refused { .. })) => Ok(refused),
            _ => Err(e),
        };
    }
    out.finish().map_err(|e| format!("finish: {e}"))?;
    tokio::time::timeout(MANUAL_REPLY_TIMEOUT, read_reply(reply))
        .await
        .map_err(|_| {
            format!(
                "the CI gave no answer within {} s",
                MANUAL_REPLY_TIMEOUT.as_secs()
            )
        })?
}

/// Names the temporary blob stores of downloads.
static DOWNLOADS: AtomicU64 = AtomicU64::new(0);

/// One `/state` exchange: the version's manifest and blobs into a temporary
/// store, then its files into `dest`. The store goes whatever happened.
async fn download(
    requester: &Requester,
    request: &StateDownload,
    dest: &Path,
) -> Result<(u64, u64), String> {
    let (mut out, reply) =
        tokio::time::timeout(CONNECT_TIMEOUT, requester.open(TransferMeta::default()))
            .await
            .map_err(|_| format!("open: no connection within {} s", CONNECT_TIMEOUT.as_secs()))?
            .map_err(|e| format!("open: {e}"))?;
    write_frame(&mut out, request).await?;
    out.finish().map_err(|e| format!("finish: {e}"))?;
    let mut body = reply.recv().await.map_err(|e| format!("reply: {e}"))?;
    match read_frame::<_, ArtifactReply>(&mut body).await? {
        Some(ArtifactReply::Sending) => {}
        Some(ArtifactReply::Error { message }) => return Err(message),
        Some(ArtifactReply::Done) | None => {
            return Err("the CI did not answer the download".to_owned());
        }
    }
    let mut chunk = Vec::new();
    let mut encoded = Vec::new();
    while zeughaus_link::enlist::read_chunk(&mut body, &mut chunk).await? {
        if encoded.len() + chunk.len() > MAX_MANIFEST_BYTES {
            return Err(format!(
                "a manifest of more than {MAX_MANIFEST_BYTES} bytes"
            ));
        }
        encoded.extend_from_slice(&chunk);
    }
    let manifest = SetManifest::decode(&encoded)?;

    let dir = std::env::temp_dir().join(format!(
        "zeughaus-state-{}-{}",
        std::process::id(),
        DOWNLOADS.fetch_add(1, Ordering::Relaxed)
    ));
    let got = receive(&mut body, &manifest, &dir, dest).await;
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
    got
}

/// Receives every blob of `manifest` from `body` into a raw store at `dir`,
/// then materializes the set into `dest`.
async fn receive(
    body: &mut (impl tokio::io::AsyncRead + Unpin),
    manifest: &SetManifest,
    dir: &Path,
    dest: &Path,
) -> Result<(u64, u64), String> {
    let joined = |e: tokio::task::JoinError| format!("the store failed: {e}");
    let store = zeughaus_blobs::Store::open(dir, false)
        .map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
    let store = Arc::new(store);
    // A fresh store lacks every blob: these are the ones the CI sends.
    let expected = zeughaus_blobs::missing(manifest, &store);
    let mut chunk = Vec::new();
    let mut total = 0u64;
    for (i, &(root, size)) in expected.iter().enumerate() {
        let head = read_frame::<_, BlobHead>(body)
            .await?
            .ok_or_else(|| format!("the download ended after {i} blobs"))?;
        if head != (BlobHead { root, size }) {
            return Err(format!("blob {i} is not the one asked for"));
        }
        let into = Arc::clone(&store);
        let mut receiving = tokio::task::spawn_blocking(move || into.receive(root, size))
            .await
            .map_err(joined)?
            .map_err(|e| format!("blob {}: {e}", hex::encode(root)))?;
        while zeughaus_link::enlist::read_chunk(body, &mut chunk).await? {
            total += chunk.len() as u64;
            if total > MAX_ARTIFACT_BYTES {
                return Err(format!("more than {MAX_ARTIFACT_BYTES} bytes"));
            }
            let bytes = std::mem::take(&mut chunk);
            (receiving, chunk) = tokio::task::spawn_blocking(move || {
                receiving.write(&bytes).map(|()| (receiving, bytes))
            })
            .await
            .map_err(joined)??;
        }
        tokio::task::spawn_blocking(move || receiving.finish())
            .await
            .map_err(joined)??;
    }
    if read_frame::<_, BlobHead>(body).await?.is_some() {
        return Err("the CI sent more blobs than the set holds".to_owned());
    }
    let files = manifest
        .entries
        .iter()
        .filter(|entry| matches!(entry, SetEntry::File { .. }))
        .count() as u64;
    let (manifest, dest) = (manifest.clone(), dest.to_owned());
    let bytes =
        tokio::task::spawn_blocking(move || zeughaus_blobs::materialize(&manifest, &store, &dest))
            .await
            .map_err(joined)??;
    Ok((files, bytes))
}

/// The frame, then each bundle as raw bytes, exactly as many as `sizes` said.
async fn send(
    out: &mut OutgoingTransfer,
    upload: &RunUpload,
    bundles: &[PathBuf],
) -> Result<(), String> {
    write_frame(out, upload).await?;
    for (index, (path, size)) in bundles.iter().zip(&upload.sizes).enumerate() {
        send_file(out, path, *size)
            .await
            .map_err(|e| format!("bundle {index}: {e}"))?;
    }
    Ok(())
}

async fn send_file(out: &mut OutgoingTransfer, path: &Path, size: u64) -> Result<(), String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut buf = vec![0u8; CHUNK];
    let mut sent = 0u64;
    while sent < size {
        let want = usize::try_from(size - sent).map_or(CHUNK, |left| left.min(CHUNK));
        let (back, filled, read) = read_chunk(file, buf, want).await?;
        (file, buf) = (back, filled);
        if read == 0 {
            break;
        }
        out.write_all(&buf[..read])
            .await
            .map_err(|e| format!("write: {e}"))?;
        sent += read as u64;
    }
    if sent != size {
        return Err(format!(
            "{} holds {sent} bytes, not the {size} announced",
            path.display()
        ));
    }
    Ok(())
}

/// One read of at most `want` bytes on the blocking pool: a disk's latency
/// must not sit on a worker thread that also drives QUIC.
async fn read_chunk(
    mut file: std::fs::File,
    mut buf: Vec<u8>,
    want: usize,
) -> Result<(std::fs::File, Vec<u8>, usize), String> {
    tokio::task::spawn_blocking(move || {
        let read = file
            .read(&mut buf[..want])
            .map_err(|e| format!("read: {e}"))?;
        Ok((file, buf, read))
    })
    .await
    .map_err(|e| format!("read: {e}"))?
}

async fn read_reply(reply: ReplyStream) -> Result<RunReply, String> {
    let mut body = reply.recv().await.map_err(|e| format!("reply: {e}"))?;
    read_frame::<_, RunReply>(&mut body)
        .await?
        .ok_or_else(|| "the CI ended the exchange without an answer".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CI: &str = "weida://sha256:0000000000000000000000000000000000000000000000000000000000000001@10.8.0.1:7444/";

    #[tokio::test]
    async fn an_unconfigured_client_says_why_on_every_call() {
        let client = Client::new(Err("no CI configured: add ci = [..] to x".to_owned()));
        let asked = client.ci(CiRequest::Overview).await.expect_err("no CI");
        assert_eq!(asked.exit, Exit::NoAnswer);
        assert!(asked.message.starts_with("no CI configured"), "{asked}");
        let upload = RunUpload {
            origin: "o".to_owned(),
            actor: "a@b".to_owned(),
            summary: "s".to_owned(),
            jobs: vec!["j".to_owned()],
            dirs: Vec::new(),
            sizes: Vec::new(),
        };
        let sent = client.manual_upload(&upload, &[]).await.expect_err("no CI");
        assert_eq!(sent.exit, Exit::NoAnswer);
        assert!(sent.message.starts_with("no CI configured"), "{sent}");
        client.shutdown().await;
    }

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`).
    mod io {
        use super::*;

        fn state(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir()
                .join(format!("zeughaus-ci-client-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("state directory");
            dir
        }

        #[test]
        fn no_ci_is_named_with_the_file_to_add_it_to() {
            let dir = state("none");
            let err = Link::resolve_given(None, &dir).err().expect("no CI");
            assert_eq!(
                err,
                format!(
                    "no CI configured: add ci = [..] to {}",
                    dir.join("zeughaus.toml").display()
                )
            );
            // An empty list is the same as no file.
            std::fs::write(dir.join("zeughaus.toml"), "remotes = []\nci = []\n").unwrap();
            assert!(
                Link::resolve_given(None, &dir)
                    .err()
                    .expect("empty")
                    .starts_with("no CI configured")
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn the_first_ci_of_the_editors_file_is_dialled_unless_one_is_given() {
            let dir = state("first");
            credentials::client_identity(&dir).expect("client key");
            std::fs::write(
            dir.join("zeughaus.toml"),
            format!("remotes = [\"weida://elsewhere/\"]\ntheme = \"x\"\nci = [\"{CI}\", \"weida://other/\"]\n"),
        )
        .unwrap();
            assert_eq!(
                Link::resolve_given(None, &dir).expect("from file").url(),
                CI
            );
            let other = CI.replace("10.8.0.1", "10.8.0.2");
            assert_eq!(
                Link::resolve_given(Some(other.clone()), &dir)
                    .expect("flag")
                    .url(),
                other
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_ci_that_is_not_pinned_or_not_a_url_is_refused() {
            let dir = state("pin");
            credentials::client_identity(&dir).expect("client key");
            let err = Link::resolve_given(Some("weida://10.8.0.1:7444/".to_owned()), &dir)
                .err()
                .expect("unpinned");
            assert!(err.contains("names no fingerprint"), "{err}");
            let err = Link::resolve_given(Some("not a url".to_owned()), &dir)
                .err()
                .expect("garbage");
            assert!(err.contains("is not valid"), "{err}");
            std::fs::write(dir.join("zeughaus.toml"), "ci = 3\n").unwrap();
            let err = Link::resolve_given(None, &dir).err().expect("bad toml");
            assert!(err.contains("zeughaus.toml"), "{err}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A fake CI under `server`, admitting `client`, that answers an
        /// overview and refuses everything else. Built on a runtime of
        /// its own, because a [`crate::sim::Endpoint`] keeps its port
        /// until the process exits and a restart needs the same one.
        struct FakeCi {
            runtime: Runtime,
            binding: weida::Binding,
            served: tokio::task::JoinHandle<()>,
            url: String,
        }

        impl FakeCi {
            async fn start(
                net: &weida::SimNet,
                bind: std::net::SocketAddr,
                server: Identity,
                client: &Identity,
            ) -> FakeCi {
                let fingerprint = server.fingerprint().expect("fingerprint");
                let trust =
                    Trust::by_address().and_pin(client.fingerprint().expect("client fingerprint"));
                let runtime = Runtime::new(crate::sim::config(net)).expect("runtime");
                let listener = runtime.listener();
                let binding = listener
                    .bind_quic(bind, weida::ServerTls::new(server).require_client(trust))
                    .await
                    .expect("bind");
                let url = EndpointAddr {
                    host: "127.0.0.1".to_owned(),
                    port: Some(binding.local_addr().port()),
                    path: "/".to_owned(),
                    peer: Some(fingerprint),
                }
                .to_string();
                let replier = listener.replier(CI_PATH).expect("/ci");
                let served = tokio::spawn(serve(replier));
                FakeCi {
                    runtime,
                    binding,
                    served,
                    url,
                }
            }

            /// Closes the port, so the next fake can bind it.
            async fn stop(self) {
                self.served.abort();
                self.binding.close().await;
                self.runtime.shutdown().await;
            }
        }

        async fn serve(replier: weida::Replier) {
            while let Ok(mut request) = replier.accept().await {
                let body = request
                    .take_body()
                    .collect(zeughaus_link::MAX_CI_REQUEST_BYTES)
                    .await
                    .expect("request");
                let reply = match CiRequest::decode(&body).expect("a CiRequest") {
                    CiRequest::Overview => CiReply::Overview {
                        overview: zeughaus_link::CiOverview {
                            channels: Vec::new(),
                            machines: Vec::new(),
                            queued: Vec::new(),
                            platforms: Vec::new(),
                            repos: Vec::new(),
                            build: 0,
                            sessions: Vec::new(),
                            claims: Vec::new(),
                            claude: None,
                            asks: Vec::new(),
                            hosts: Vec::new(),
                        },
                    },
                    _ => CiReply::Error {
                        message: "not served".to_owned(),
                    },
                };
                let mut out = request.reply(TransferMeta::default()).await.expect("reply");
                out.write_all(&reply.encode()).await.expect("write");
                out.finish().expect("finish");
            }
        }

        /// A CI restart breaks the connection the client keeps; the next
        /// question is answered all the same. A CI that is killed instead
        /// sends no close, which a test in one process cannot do; the retry
        /// of [`Client::ci`] covers that case.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_read_after_a_ci_restart_is_answered() {
            let net = weida::SimNet::new();
            let server = Identity::generate_for(["127.0.0.1"]).expect("server identity");
            let client_identity = Identity::generate_for(["client"]).expect("client identity");
            let any = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
            let ci = FakeCi::start(&net, any, server.clone(), &client_identity).await;
            let bind = ci.binding.local_addr();
            let client = Client::with_network(
                Ok(Link::new(ci.url.clone(), client_identity.clone())),
                Network::sim(&net),
            );
            client.ci(CiRequest::Overview).await.expect("first answer");

            ci.stop().await;
            let ci = FakeCi::start(&net, bind, server, &client_identity).await;
            client
                .ci(CiRequest::Overview)
                .await
                .expect("answered after the restart");
            client.shutdown().await;
            ci.stop().await;
        }
    }
}

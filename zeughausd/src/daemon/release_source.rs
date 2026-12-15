//! The releases the daemon's updater follows: the channel releases of
//! [`RELEASE_REPO`] at the first CI of `zeughausd.toml`, asked over the CI's
//! `/releases` with this host's key. The updater's thread blocks on the
//! daemon's runtime for each answer.

use std::path::Path;
use std::time::Duration;

use weida::{Requester, TransferMeta};
use zeughaus_link::RELEASES_PATH;
use zeughaus_link::enlist::{read_frame, write_frame};
use zeughaus_link::release::{ReleaseReply, ReleaseRequest};
use zeughaus_route::client::base;
use zeughaus_update::{DOWNLOAD_LIMIT, LATEST_LIMIT, RELEASE_REPO, Source};

/// What opening the exchange of a fetch may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

pub struct CiSource {
    handle: tokio::runtime::Handle,
    requester: Requester,
    /// The CI's `/releases`.
    url: String,
}

impl CiSource {
    /// The releases at the CI `ci_url` names, asked through `requester` on
    /// the runtime of `handle`.
    pub fn new(handle: tokio::runtime::Handle, requester: Requester, ci_url: &str) -> CiSource {
        CiSource {
            handle,
            requester,
            url: format!("{}{RELEASES_PATH}", base(ci_url)),
        }
    }

    /// Dials the CI anew. weida keeps an address alive once its first dial
    /// succeeded, but not one whose first dial failed or whose redial gave
    /// up.
    async fn dial(&self) -> Result<(), String> {
        self.requester.disconnect(&self.url);
        self.requester
            .connect(&self.url)
            .await
            .map_err(|e| format!("cannot reach the CI at {}: {e}", self.url))
    }

    /// `exchange` on a connection to the CI: dialled first when there is
    /// none, and once more after a failure that left none.
    async fn connected<T, F>(&self, exchange: impl Fn() -> F) -> Result<T, String>
    where
        F: Future<Output = Result<T, String>>,
    {
        if self.requester.peer_count() == 0 {
            self.dial().await?;
        }
        match exchange().await {
            Err(_) if self.requester.peer_count() == 0 => {
                self.dial().await?;
                exchange().await
            }
            answered => answered,
        }
    }

    /// One `Latest` exchange.
    async fn ask_latest(&self, channel: &str) -> Result<Option<u64>, String> {
        let request = ReleaseRequest::Latest {
            repo: RELEASE_REPO.to_owned(),
            channel: channel.to_owned(),
        };
        let (mut out, reply) = self
            .requester
            .open(TransferMeta::default())
            .await
            .map_err(|e| format!("open: {e}"))?;
        write_frame(&mut out, &request).await?;
        out.finish().map_err(|e| format!("finish: {e}"))?;
        let mut body = reply.recv().await.map_err(|e| format!("reply: {e}"))?;
        match read_frame::<_, ReleaseReply>(&mut body).await? {
            Some(ReleaseReply::Latest { build }) => Ok(build),
            Some(ReleaseReply::Error { message }) => Err(message),
            None => Err(format!("{}: no answer", self.url)),
        }
    }
}

impl Source for CiSource {
    fn latest(&self, channel: &str) -> Result<Option<u64>, String> {
        self.handle.block_on(async {
            tokio::time::timeout(
                LATEST_LIMIT,
                self.connected(move || self.ask_latest(channel)),
            )
            .await
            .map_err(|_| {
                format!(
                    "{}: no answer within {} s",
                    self.url,
                    LATEST_LIMIT.as_secs()
                )
            })?
        })
    }

    fn fetch(&self, channel: &str, build: u64, paths: &[String], dir: &Path) -> Result<(), String> {
        let request = ReleaseRequest::Files {
            repo: RELEASE_REPO.to_owned(),
            channel: channel.to_owned(),
            build,
            paths: paths.to_vec(),
        };
        let (requester, request) = (&self.requester, &request);
        self.handle.block_on(async {
            tokio::time::timeout(
                DOWNLOAD_LIMIT,
                self.connected(move || async move {
                    zeughaus_blobs::fetch::download(requester, request, dir, CONNECT_TIMEOUT)
                        .await
                        .map(drop)
                }),
            )
            .await
            .map_err(|_| {
                format!(
                    "{}: build {build} did not arrive within {} s",
                    self.url,
                    DOWNLOAD_LIMIT.as_secs()
                )
            })?
        })
    }
}

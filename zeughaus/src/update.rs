//! The editor's own update. It follows the channel `editor.toml` names
//! (`channel`, `dev` unless it names another) at the first CI of
//! `zeughaus.toml`: a newer build is fetched over the CI's `/releases`,
//! checked as the daemon's updater checks one (the manifest's signature, the
//! archive's size and SHA-256, the new binary's `version`) and staged
//! ([`zeughaus_update::managed`]). A notice then offers the restart into it;
//! the next start switches as well. A build nobody stamped (a cargo build,
//! the headless agent editor) neither follows a channel nor hands its start
//! off.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use iced::Subscription;
use iced::futures::{SinkExt, Stream};
use weida::{Requester, TransferMeta};
use zeughaus_link::RELEASES_PATH;
use zeughaus_link::enlist::{read_frame, write_frame};
use zeughaus_link::release::{ReleaseReply, ReleaseRequest};
use zeughaus_update::manifest::{self, Manifest};
use zeughaus_update::{DOWNLOAD_LIMIT, Failed, LATEST_LIMIT, RELEASE_REPO, managed};

use crate::message::Message;
use crate::transport::{Endpoint, QUIC, client_tls, first_dial};

/// The wait before the first look: the window comes first.
const FIRST_LOOK: Duration = Duration::from_secs(10);

/// The time between two looks at the channel.
const INTERVAL: Duration = Duration::from_secs(60);

/// What opening the exchange of a fetch may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The newest build this process staged or that failed its checks: neither
/// changes a minute later. A build whose files did not arrive is fetched
/// again at the next look.
static ATTEMPTED: AtomicU64 = AtomicU64::new(0);

/// The newest build whose files did not arrive, said once.
static UNFETCHED: AtomicU64 = AtomicU64::new(0);

/// What a start does first, after `version`: hands the start to a newer
/// build this editor staged, and confirms the staged build it runs once it
/// has run long enough.
pub fn boot() {
    let own = manifest::own_build();
    if let Some(exe) = managed::handoff(own) {
        let e = crate::restart::hand_off(&exe);
        eprintln!("[update] cannot start {}: {e}", exe.display());
    }
    if own != 0 && runs_staged() {
        managed::confirm_later(own);
    }
}

/// Whether this process runs a build under [`managed::app_dir`]. Both paths
/// are compared canonical: on Windows a canonical path is a `\\?\` one, which
/// never starts like the plain path `current_exe` answers.
fn runs_staged() -> bool {
    let (Ok(exe), Some(app)) = (std::env::current_exe(), managed::app_dir()) else {
        return false;
    };
    match (std::fs::canonicalize(exe), std::fs::canonicalize(app)) {
        (Ok(exe), Ok(app)) => exe.starts_with(app),
        _ => false,
    }
}

/// Follows `channel` at the CI `ci`; nothing without a CI, or for a build
/// nobody stamped.
pub fn subscription(ci: Option<String>, channel: String) -> Subscription<Message> {
    match ci {
        Some(ci) if manifest::own_build() != 0 => Subscription::run_with((ci, channel), follow),
        _ => Subscription::none(),
    }
}

/// Looks at the channel once a minute and stages every build that is
/// newer than this one.
fn follow(target: &(String, String)) -> impl Stream<Item = Message> + use<> {
    let (ci, channel) = target.clone();
    iced::stream::channel(1, async move |mut out| {
        let own = manifest::own_build();
        let Some(quic) = QUIC.as_ref() else {
            eprintln!("[update] no QUIC runtime: not following {channel}");
            return;
        };
        let url = match Endpoint(ci).path(RELEASES_PATH) {
            Ok(url) => url,
            Err(e) => {
                eprintln!("[update] {e}");
                return;
            }
        };
        tokio::time::sleep(FIRST_LOOK).await;
        let requester = quic.requester(client_tls());
        if let Err(e) = first_dial(&url, || requester.connect(&url)).await {
            eprintln!("[update] {e}");
            return;
        }
        // Said once per outage, not once a minute.
        let mut unreachable = false;
        loop {
            match latest(&requester, &channel).await {
                Ok(latest) => {
                    unreachable = false;
                    if let Some(build) = latest.filter(|&build| wanted(build, own)) {
                        match stage(&requester, &channel, build, own).await {
                            Ok(exe) => {
                                ATTEMPTED.fetch_max(build, Ordering::Relaxed);
                                if out.send(Message::UpdateReady { build, exe }).await.is_err() {
                                    return;
                                }
                            }
                            Err(Failed::Build(e)) => {
                                ATTEMPTED.fetch_max(build, Ordering::Relaxed);
                                eprintln!("[update] build {build}: {e}");
                            }
                            Err(Failed::Fetch(e)) => {
                                if UNFETCHED.fetch_max(build, Ordering::Relaxed) < build {
                                    eprintln!(
                                        "[update] build {build}: {e}; the next look tries again"
                                    );
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    if !unreachable {
                        eprintln!("[update] {url}: {e}");
                    }
                    unreachable = true;
                }
            }
            tokio::time::sleep(INTERVAL).await;
        }
    })
}

/// Whether `build` is worth an attempt: newer than this build and than
/// every build staged or given up, and not refused after it failed to come
/// up.
fn wanted(build: u64, own: u64) -> bool {
    build > own && build > ATTEMPTED.load(Ordering::Relaxed) && managed::refused() != Some(build)
}

/// The newest build of `channel`, `None` while none is published.
async fn latest(requester: &Requester, channel: &str) -> Result<Option<u64>, String> {
    let request = ReleaseRequest::Latest {
        repo: RELEASE_REPO.to_owned(),
        channel: channel.to_owned(),
    };
    let ask = async {
        let (mut out, reply) = requester
            .open(TransferMeta::default())
            .await
            .map_err(|e| format!("open: {e}"))?;
        write_frame(&mut out, &request).await?;
        out.finish().map_err(|e| format!("finish: {e}"))?;
        let mut body = reply.recv().await.map_err(|e| format!("reply: {e}"))?;
        match read_frame::<_, ReleaseReply>(&mut body).await? {
            Some(ReleaseReply::Latest { build }) => Ok(build),
            Some(ReleaseReply::Error { message }) => Err(message),
            None => Err("no answer".to_owned()),
        }
    };
    tokio::time::timeout(LATEST_LIMIT, ask)
        .await
        .map_err(|_| format!("no answer within {} s", LATEST_LIMIT.as_secs()))?
}

/// Fetches `build` into a directory of this process's own (another window
/// of the user may fetch the same build at once), checks and stages it, and
/// answers the binary a restart starts. The directory goes either way.
async fn stage(
    requester: &Requester,
    channel: &str,
    build: u64,
    own: u64,
) -> Result<PathBuf, Failed> {
    let dir = managed::app_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("zeughaus"))
        .join("updates")
        .join(format!("{build}-{}", std::process::id()));
    let staged = fetch_and_stage(requester, channel, build, own, dir.clone()).await;
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
    staged
}

async fn fetch_and_stage(
    requester: &Requester,
    channel: &str,
    build: u64,
    own: u64,
    dir: PathBuf,
) -> Result<PathBuf, Failed> {
    let fresh = dir.clone();
    tokio::task::spawn_blocking(move || {
        // What attempts cut short left: this process's, and other windows'
        // once they are a day old.
        if let Some(updates) = fresh.parent() {
            remove_stale_downloads(updates);
        }
        let _ = std::fs::remove_dir_all(&fresh);
        std::fs::create_dir_all(&fresh)
            .map_err(|e| format!("cannot create {}: {e}", fresh.display()))
    })
    .await
    .map_err(|e| format!("cannot create the download directory: {e}"))??;
    let signed = vec![
        manifest::MANIFEST_FILE.to_owned(),
        manifest::SIGNATURE_FILE.to_owned(),
    ];
    files(requester, channel, build, signed, &dir)
        .await
        .map_err(Failed::Fetch)?;
    let manifest = manifest::verified(&dir, manifest::TRUSTED_KEYS, build, channel)?;
    let platform = manifest::host_platform().ok_or_else(|| {
        format!(
            "no release is built for {} on {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let artifact = manifest.artifact(platform)?.clone();
    files(requester, channel, build, vec![artifact.file.clone()], &dir)
        .await
        .map_err(Failed::Fetch)?;
    let placed = tokio::task::spawn_blocking(move || {
        artifact.check(&dir.join(&artifact.file))?;
        put_in_place(&dir, &manifest, own)
    })
    .await
    .map_err(|e| format!("the stage failed: {e}"))??;
    Ok(placed)
}

/// Removes the download directories (`<build>-<pid>`) under `updates` that
/// are a day old: a window that ended in the middle of a fetch left them.
/// The trial state beside them stays.
fn remove_stale_downloads(updates: &Path) {
    for entry in std::fs::read_dir(updates).into_iter().flatten().flatten() {
        let download = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.contains('-'));
        if download && managed::is_stale(&entry) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The files `paths` of `build` into `dir`.
async fn files(
    requester: &Requester,
    channel: &str,
    build: u64,
    paths: Vec<String>,
    dir: &Path,
) -> Result<(), String> {
    let request = ReleaseRequest::Files {
        repo: RELEASE_REPO.to_owned(),
        channel: channel.to_owned(),
        build,
        paths,
    };
    tokio::time::timeout(
        DOWNLOAD_LIMIT,
        zeughaus_blobs::fetch::download(requester, &request, dir, CONNECT_TIMEOUT),
    )
    .await
    .map_err(|_| format!("not fetched within {} s", DOWNLOAD_LIMIT.as_secs()))?
    .map(drop)
}

/// Puts the checked release in `dir` where the next start runs it, and
/// answers the binary a restart starts: the staged copy.
#[cfg(not(target_os = "macos"))]
fn put_in_place(dir: &Path, manifest: &Manifest, own: u64) -> Result<PathBuf, String> {
    managed::stage(dir, manifest, own)
}

/// Puts the checked release in `dir` where the next start runs it, and
/// answers the binary a restart starts: the bundle this editor runs from,
/// replaced.
#[cfg(target_os = "macos")]
fn put_in_place(dir: &Path, manifest: &Manifest, _own: u64) -> Result<PathBuf, String> {
    let exe = crate::restart::remembered().ok_or("this editor was not located at start")?;
    managed::stage_app(dir, manifest, &exe)
}

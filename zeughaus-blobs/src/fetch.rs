//! Downloads of a set from the CI: one exchange that answers like a state
//! download (`ArtifactReply::Sending`, the manifest as chunks and an end
//! marker, then each blob the set holds), received into a temporary raw store
//! and laid out under a directory.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use weida::{Requester, TransferMeta};
use zeughaus_link::enlist::{
    ArtifactReply, BlobHead, MAX_ARTIFACT_BYTES, MAX_MANIFEST_BYTES, SetEntry, SetManifest,
    read_frame, write_frame,
};

use crate::{Store, materialize, missing};

/// Names the temporary blob stores of downloads.
static DOWNLOADS: AtomicU64 = AtomicU64::new(0);

/// One exchange of `request`: the set's manifest and blobs into a temporary
/// store, then its files into `dest`. The store goes whatever happened.
/// Answers the set's files and bytes.
pub async fn download<R: serde::Serialize>(
    requester: &Requester,
    request: &R,
    dest: &Path,
    connect_timeout: Duration,
) -> Result<(u64, u64), String> {
    let (mut out, reply) =
        tokio::time::timeout(connect_timeout, requester.open(TransferMeta::default()))
            .await
            .map_err(|_| format!("open: no connection within {} s", connect_timeout.as_secs()))?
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
        "zeughaus-download-{}-{}",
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
    let store =
        Store::open(dir, false).map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
    let store = Arc::new(store);
    // A fresh store lacks every blob: these are the ones the CI sends.
    let expected = missing(manifest, &store);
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
    let bytes = tokio::task::spawn_blocking(move || materialize(&manifest, &store, &dest))
        .await
        .map_err(joined)??;
    Ok((files, bytes))
}

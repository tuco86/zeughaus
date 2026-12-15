//! Job state: the stores a job names with `state = [..]`, kept by the CI from
//! one pipeline to the next, independent of workspaces, `clean` and runner
//! budgets.
//!
//! A version of a store is a set on the state shelf ([`Shelf::state`]):
//! `ci/state/sets/<repo>.<number>.<name>.set`, `number` being the pipeline
//! that saved it, its files in `ci/state/blobs`. Only recording beyond
//! [`STATE_VERSIONS`] and a delete remove a version.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use weida::{IncomingRequest, Replier, TransferMeta};
use zeughaus_blobs::Store;
use zeughaus_link::ci::StateDownload;
use zeughaus_link::enlist::{
    ARTIFACT_CHUNK, ArtifactReply, SetEntry, SetManifest, read_frame, write_chunk, write_end,
    write_frame,
};
use zeughaus_link::{StateVersionView, StateView};

use crate::config::{Shared, valid_name};
use crate::shelf::{Shelf, blob_heads};
use crate::transport::editor_principal;

/// The versions the CI keeps of each store.
pub const STATE_VERSIONS: usize = 3;

/// Every store of `repo` by name, versions newest first. A version that
/// cannot be read is left out and logged.
pub fn list(state_dir: &Path, repo: &str) -> Result<Vec<StateView>, String> {
    if !valid_name(repo) {
        return Err(format!("{repo:?} is no repository name"));
    }
    let mut found: Vec<(String, u64, PathBuf)> = Shelf::state(state_dir)
        .recorded()?
        .into_iter()
        .filter(|(r, _, _, _)| r == repo)
        .map(|(_, number, name, path)| (name, number, path))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut states: Vec<StateView> = Vec::new();
    for (name, number, path) in found {
        let version = match version_view(&path, number) {
            Ok(version) => version,
            Err(e) => {
                eprintln!("[ci] state {}: {e}; skipped", path.display());
                continue;
            }
        };
        match states.last_mut() {
            Some(state) if state.name == name => state.versions.push(version),
            _ => states.push(StateView {
                name,
                versions: vec![version],
            }),
        }
    }
    Ok(states)
}

fn version_view(path: &Path, number: u64) -> Result<StateVersionView, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let saved = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let manifest = SetManifest::decode(&bytes)?;
    let files = manifest
        .entries
        .iter()
        .filter(|e| matches!(e, SetEntry::File { .. }))
        .count() as u64;
    Ok(StateVersionView {
        number,
        saved,
        bytes: manifest.files(),
        files,
    })
}

/// Answers `/state` downloads until the replier goes away, which for this
/// process means never; each exchange has a task of its own.
pub async fn serve(replier: Replier, state_dir: PathBuf, config: Arc<Shared>) {
    let shelf = Shelf::state(&state_dir);
    let store = match Store::open(&shelf.blobs, true) {
        Ok(store) => Arc::new(store),
        Err(e) => {
            eprintln!(
                "[ci] no state service: cannot open {}: {e}",
                shelf.blobs.display()
            );
            return;
        }
    };
    let service = Arc::new(StateService {
        shelf,
        config,
        store,
    });
    loop {
        match replier.accept().await {
            Ok(request) => {
                let service = Arc::clone(&service);
                tokio::spawn(async move { service.exchange(request).await });
            }
            Err(e) => {
                eprintln!("[ci] stopped accepting state downloads: {e}");
                return;
            }
        }
    }
}

struct StateService {
    shelf: Shelf,
    config: Arc<Shared>,
    store: Arc<Store>,
}

impl StateService {
    async fn exchange(&self, mut request: IncomingRequest) {
        if let Err(why) = editor_principal(&self.config.get(), request.meta()) {
            eprintln!("[ci] refused a state download from a peer that {why}");
            request.refuse(weida::ErrorCode::Rejected).await;
            return;
        }
        let mut body = request.take_body();
        let asked = match read_frame::<_, StateDownload>(&mut body).await {
            Ok(Some(asked)) => asked,
            Ok(None) => return,
            Err(e) => {
                eprintln!("[ci] unreadable state download: {e}");
                request.refuse(weida::ErrorCode::Rejected).await;
                return;
            }
        };
        let mut reply = match request.reply(TransferMeta::default()).await {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("[ci] cannot open the reply half of a state download: {e}");
                return;
            }
        };
        let sent = match self.version(&asked) {
            Ok(manifest) => send_set(&self.store, &manifest, &mut reply).await,
            Err(message) => write_frame(&mut reply, &ArtifactReply::Error { message }).await,
        };
        if let Err(e) = sent {
            eprintln!(
                "[ci] state {} #{} of {}: download failed: {e}",
                asked.name, asked.version, asked.repo
            );
        }
        let _ = reply.finish();
    }

    /// The manifest the download names, of a repository of `ci.toml`.
    fn version(&self, asked: &StateDownload) -> Result<SetManifest, String> {
        let StateDownload {
            repo,
            name,
            version,
        } = asked;
        if !self.config.get().repos.contains_key(repo) {
            return Err(format!("no repository {repo}"));
        }
        self.shelf
            .read(repo, name, *version)?
            .ok_or_else(|| format!("no version #{version} of state {name} in {repo}"))
    }
}

/// `Sending`, the manifest as chunks and an end marker, then every distinct
/// file's blob in manifest order, out of `store`: a set downloaded from a
/// shelf.
pub async fn send_set(
    store: &Store,
    manifest: &SetManifest,
    reply: &mut weida::OutgoingTransfer,
) -> Result<(), String> {
    write_frame(reply, &ArtifactReply::Sending).await?;
    for chunk in manifest.encode().chunks(ARTIFACT_CHUNK) {
        write_chunk(reply, chunk).await?;
    }
    write_end(reply).await?;
    crate::artifacts::stream_blobs(store, blob_heads(manifest), reply).await
}

#[cfg(test)]
mod tests {
    mod io {
        use super::super::*;

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("zci-state-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create the scratch directory");
            dir
        }

        fn manifest(sizes: &[u64]) -> SetManifest {
            let mut entries = vec![SetEntry::Dir {
                path: "d".to_owned(),
            }];
            for (i, size) in sizes.iter().enumerate() {
                entries.push(SetEntry::File {
                    path: format!("d/f{i}"),
                    size: *size,
                    root: [i as u8 + 1; 32],
                    executable: false,
                });
            }
            SetManifest { entries }
        }

        #[test]
        fn the_three_newest_versions_stay_and_the_newest_pipeline_wins() {
            let dir = scratch("versions");
            let shelf = Shelf::state(&dir);
            for number in 1..=4 {
                shelf
                    .record("demo", "corpus", number, &manifest(&[number]))
                    .unwrap();
            }
            assert_eq!(shelf.versions("demo", "corpus").unwrap(), [4, 3, 2]);
            assert_eq!(shelf.latest("demo", "corpus").unwrap(), Some(4));
            assert_eq!(
                shelf.read("demo", "corpus", 4).unwrap(),
                Some(manifest(&[4]))
            );
            assert_eq!(shelf.read("demo", "corpus", 1).unwrap(), None);

            shelf.record("demo", "corpus", 1, &manifest(&[1])).unwrap();
            assert_eq!(shelf.latest("demo", "corpus").unwrap(), Some(4));
            assert_eq!(shelf.latest("demo", "other").unwrap(), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn list_shows_one_repository_with_bytes_and_files() {
            let dir = scratch("list");
            let shelf = Shelf::state(&dir);
            shelf.record("demo", "corpus", 1, &manifest(&[10])).unwrap();
            shelf
                .record("demo", "corpus", 2, &manifest(&[10, 20]))
                .unwrap();
            shelf.record("demo", "notes", 5, &manifest(&[])).unwrap();
            shelf.record("else", "corpus", 9, &manifest(&[1])).unwrap();

            let states = list(&dir, "demo").unwrap();
            let names: Vec<&str> = states.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(names, ["corpus", "notes"]);
            let corpus: Vec<(u64, u64, u64)> = states[0]
                .versions
                .iter()
                .map(|v| (v.number, v.bytes, v.files))
                .collect();
            assert_eq!(corpus, [(2, 30, 2), (1, 10, 1)]);
            assert!(states[0].versions[0].saved > 0);
            assert_eq!(states[1].versions[0].files, 0);
            assert!(list(&dir, "nothing").unwrap().is_empty());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn delete_takes_one_version_or_the_store() {
            let dir = scratch("delete");
            let shelf = Shelf::state(&dir);
            for number in 1..=3 {
                shelf
                    .record("demo", "corpus", number, &manifest(&[number]))
                    .unwrap();
            }
            shelf.delete("demo", "corpus", Some(3)).unwrap();
            assert_eq!(shelf.versions("demo", "corpus").unwrap(), [2, 1]);
            assert_eq!(
                shelf.delete("demo", "corpus", Some(3)),
                Err("no version #3 of state corpus in demo".to_owned())
            );
            shelf.delete("demo", "corpus", None).unwrap();
            assert!(shelf.versions("demo", "corpus").unwrap().is_empty());
            assert_eq!(
                shelf.delete("demo", "corpus", None),
                Err("no state corpus in demo".to_owned())
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

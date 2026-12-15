//! The `/releases` service: the channel releases of the CI's repositories
//! (`Shelf::release`) for the hosts that update from them and the editors.
//! A `Latest` names a channel's newest build; `Files` sends files of one
//! build as a state download does, out of the release store.

use std::path::PathBuf;
use std::sync::Arc;

use weida::{IncomingRequest, Replier, TransferMeta};
use zeughaus_blobs::Store;
use zeughaus_link::enlist::{ArtifactReply, SetEntry, SetManifest, read_frame, write_frame};
use zeughaus_link::release::{ReleaseReply, ReleaseRequest};

use crate::config::{CiConfig, Shared, valid_name};
use crate::shelf::Shelf;
use crate::transport::{editor_principal, principal_of};

/// Answers `/releases` until the replier goes away, which for this process
/// means never; each exchange has a task of its own.
pub async fn serve(replier: Replier, state_dir: PathBuf, config: Arc<Shared>) {
    let shelf = Shelf::release(&state_dir);
    let store = match Store::open(&shelf.blobs, true) {
        Ok(store) => Arc::new(store),
        Err(e) => {
            eprintln!(
                "[ci] no release service: cannot open {}: {e}",
                shelf.blobs.display()
            );
            return;
        }
    };
    let service = Arc::new(Releases {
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
                eprintln!("[ci] stopped serving releases: {e}");
                return;
            }
        }
    }
}

/// The release shelf and its store, as `/releases` and the HTTPS listener
/// read them.
pub struct Releases {
    pub shelf: Shelf,
    pub config: Arc<Shared>,
    pub store: Arc<Store>,
}

impl Releases {
    async fn exchange(&self, mut request: IncomingRequest) {
        let config = self.config.get();
        let host = principal_of(request.meta()).is_some_and(|p| config.is_host_fingerprint(&p));
        if !host && editor_principal(&config, request.meta()).is_err() {
            eprintln!("[ci] refused a release request from a peer that is neither host nor editor");
            request.refuse(weida::ErrorCode::Rejected).await;
            return;
        }
        let mut body = request.take_body();
        let asked = match read_frame::<_, ReleaseRequest>(&mut body).await {
            Ok(Some(asked)) => asked,
            Ok(None) => return,
            Err(e) => {
                eprintln!("[ci] unreadable release request: {e}");
                request.refuse(weida::ErrorCode::Rejected).await;
                return;
            }
        };
        let mut reply = match request.reply(TransferMeta::default()).await {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("[ci] cannot open the reply half of a release request: {e}");
                return;
            }
        };
        let sent = match asked {
            ReleaseRequest::Latest { repo, channel } => {
                let answer = match self.latest(&config, &repo, &channel) {
                    Ok(build) => ReleaseReply::Latest { build },
                    Err(message) => ReleaseReply::Error { message },
                };
                write_frame(&mut reply, &answer).await
            }
            ReleaseRequest::Files {
                repo,
                channel,
                build,
                paths,
            } => match self.files(&config, &repo, &channel, build, &paths) {
                Ok(manifest) => crate::state::send_set(&self.store, &manifest, &mut reply).await,
                Err(message) => write_frame(&mut reply, &ArtifactReply::Error { message }).await,
            },
        };
        if let Err(e) = sent {
            eprintln!("[ci] release request failed: {e}");
        }
        let _ = reply.finish();
    }

    /// The newest build of `channel` of `repo`, a repository of `ci.toml`.
    pub fn latest(
        &self,
        config: &CiConfig,
        repo: &str,
        channel: &str,
    ) -> Result<Option<u64>, String> {
        check(config, repo, channel)?;
        self.shelf.latest(repo, channel)
    }

    /// The manifest of build `build` of `channel`.
    pub fn build(
        &self,
        config: &CiConfig,
        repo: &str,
        channel: &str,
        build: u64,
    ) -> Result<SetManifest, String> {
        check(config, repo, channel)?;
        self.shelf
            .read(repo, channel, build)?
            .ok_or_else(|| format!("no build {build} on {channel} of {repo}"))
    }

    /// The files `paths` of a build, in manifest order: what `Files` sends.
    fn files(
        &self,
        config: &CiConfig,
        repo: &str,
        channel: &str,
        build: u64,
        paths: &[String],
    ) -> Result<SetManifest, String> {
        let manifest = self.build(config, repo, channel, build)?;
        files_of(&manifest, paths, build)
    }
}

fn check(config: &CiConfig, repo: &str, channel: &str) -> Result<(), String> {
    if !config.repos.contains_key(repo) {
        return Err(format!("no repository {repo}"));
    }
    if !valid_name(channel) {
        return Err(format!("{channel} is no channel name"));
    }
    Ok(())
}

/// The files of `manifest` that `paths` names, in manifest order; a path it
/// lacks is an error.
pub fn files_of(
    manifest: &SetManifest,
    paths: &[String],
    build: u64,
) -> Result<SetManifest, String> {
    let file = |entry: &SetEntry| match entry {
        SetEntry::File { path, .. } => Some(path.clone()),
        SetEntry::Dir { .. } => None,
    };
    if let Some(missing) = paths.iter().find(|path| {
        !manifest
            .entries
            .iter()
            .any(|e| file(e).as_ref() == Some(path))
    }) {
        return Err(format!("no {missing} in build {build}"));
    }
    Ok(SetManifest {
        entries: manifest
            .entries
            .iter()
            .filter(|entry| file(entry).is_some_and(|path| paths.contains(&path)))
            .cloned()
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> SetEntry {
        SetEntry::File {
            path: path.to_owned(),
            size: 1,
            root: [1; 32],
            executable: false,
        }
    }

    #[test]
    fn a_files_request_gets_the_named_files_in_manifest_order() {
        let manifest = SetManifest {
            entries: vec![
                entry("manifest.json"),
                SetEntry::Dir {
                    path: "d".to_owned(),
                },
                entry("manifest.sig"),
                entry("zeughaus-linux-amd64.tar.gz"),
            ],
        };
        let asked = ["manifest.sig".to_owned(), "manifest.json".to_owned()];
        assert_eq!(
            files_of(&manifest, &asked, 7).unwrap().entries,
            [entry("manifest.json"), entry("manifest.sig")]
        );
        assert_eq!(
            files_of(&manifest, &["d".to_owned()], 7),
            Err("no d in build 7".to_owned())
        );
    }
}

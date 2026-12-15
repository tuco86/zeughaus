//! Versioned sets the CI keeps beyond the artifact store's expiry: the
//! versions of a job's state stores and the channel releases of a
//! repository.
//!
//! A version is a [`SetManifest`] recorded under `sets` as
//! `<repo>.<number>.<name>.set`, `number` being the pipeline that made it and
//! the file's mtime the time it was made; its files are zstd blobs in the
//! compressed store `blobs`. Each shelf has directories of its own, apart
//! from the artifact store, so neither its expiry nor `artifact_store_gb`
//! ever removes a version: only [`Shelf::record`] (beyond `keep`) and
//! [`Shelf::delete`] do, and the sweep then takes the blobs no version names.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use zeughaus_blobs::{read_set, record_set};
use zeughaus_link::enlist::{BlobHead, SetEntry, SetManifest, parse_run_id, run_id};

use crate::config::valid_name;

/// The releases the CI keeps of each channel of a repository.
pub const RELEASES_KEPT: usize = 2;

/// Versioned sets: `<sets>/<repo>.<number>.<name>.set`, their files as zstd
/// blobs in `blobs`; the newest `keep` per (repo, name).
#[derive(Debug, Clone)]
pub struct Shelf {
    pub blobs: PathBuf,
    pub sets: PathBuf,
    pub keep: usize,
    /// What a name is, in errors: a state store or a channel.
    pub what: &'static str,
}

impl Shelf {
    /// The versions of job state stores, `ci/state`.
    pub fn state(state_dir: &Path) -> Shelf {
        let dir = crate::ci_dir(state_dir).join("state");
        Shelf {
            blobs: dir.join("blobs"),
            sets: dir.join("sets"),
            keep: crate::state::STATE_VERSIONS,
            what: "state",
        }
    }

    /// The channel releases of every repository, `ci/release`.
    pub fn release(state_dir: &Path) -> Shelf {
        let dir = crate::ci_dir(state_dir).join("release");
        Shelf {
            blobs: dir.join("blobs"),
            sets: dir.join("sets"),
            keep: RELEASES_KEPT,
            what: "channel",
        }
    }

    fn check_names(&self, repo: &str, name: &str) -> Result<(), String> {
        if !valid_name(repo) {
            return Err(format!("{repo:?} is no repository name"));
        }
        if !valid_name(name) {
            return Err(format!("{name:?} is no {} name", self.what));
        }
        Ok(())
    }

    /// Every recorded version as (repo, number, name, path).
    pub fn recorded(&self) -> Result<Vec<(String, u64, String, PathBuf)>, String> {
        let read = match std::fs::read_dir(&self.sets) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.sets.display())),
        };
        let mut out = Vec::new();
        for entry in read.flatten() {
            let file = entry.file_name();
            let Some(id) = file.to_str().and_then(|f| f.strip_suffix(".set")) else {
                continue;
            };
            if let Some((repo, number, name)) = parse_run_id(id) {
                out.push((repo, number, name, entry.path()));
            }
        }
        Ok(out)
    }

    /// The version numbers of one name, newest first.
    pub fn versions(&self, repo: &str, name: &str) -> Result<Vec<u64>, String> {
        self.check_names(repo, name)?;
        let mut numbers: Vec<u64> = self
            .recorded()?
            .into_iter()
            .filter(|(r, _, n, _)| r == repo && n == name)
            .map(|(_, number, _, _)| number)
            .collect();
        numbers.sort_unstable_by(|a, b| b.cmp(a));
        Ok(numbers)
    }

    /// The newest version of a name, `None` while it has none.
    pub fn latest(&self, repo: &str, name: &str) -> Result<Option<u64>, String> {
        Ok(self.versions(repo, name)?.first().copied())
    }

    /// The manifest of one version, `None` when there is no such version.
    pub fn read(&self, repo: &str, name: &str, number: u64) -> Result<Option<SetManifest>, String> {
        self.check_names(repo, name)?;
        read_set(&self.sets, &run_id(repo, number, name))
    }

    /// Records `manifest` as version `number` of the name, then removes the
    /// versions beyond the `keep` highest numbers. A lower number recorded
    /// after a higher one is kept as a version but never becomes the newest:
    /// the newest pipeline wins.
    pub fn record(
        &self,
        repo: &str,
        name: &str,
        number: u64,
        manifest: &SetManifest,
    ) -> Result<(), String> {
        self.check_names(repo, name)?;
        record_set(&self.sets, &run_id(repo, number, name), manifest)?;
        for old in self.versions(repo, name)?.into_iter().skip(self.keep) {
            self.remove(repo, name, old)?;
        }
        Ok(())
    }

    /// Removes one version of a name, or every version when `version` is
    /// `None`. Their blobs go with the next sweep.
    pub fn delete(&self, repo: &str, name: &str, version: Option<u64>) -> Result<(), String> {
        let what = self.what;
        let numbers = self.versions(repo, name)?;
        let doomed: Vec<u64> = match version {
            None if numbers.is_empty() => return Err(format!("no {what} {name} in {repo}")),
            None => numbers,
            Some(v) if !numbers.contains(&v) => {
                return Err(format!("no version #{v} of {what} {name} in {repo}"));
            }
            Some(v) => vec![v],
        };
        for number in doomed {
            self.remove(repo, name, number)?;
        }
        Ok(())
    }

    fn remove(&self, repo: &str, name: &str, number: u64) -> Result<(), String> {
        let path = self
            .sets
            .join(format!("{}.set", run_id(repo, number, name)));
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// The blob of every distinct file of `manifest` that has bytes, in
/// manifest order: an empty file needs none.
pub fn blob_heads(manifest: &SetManifest) -> Vec<BlobHead> {
    let mut seen = HashSet::new();
    manifest
        .entries
        .iter()
        .filter_map(|entry| match entry {
            SetEntry::File { root, size, .. } if *size > 0 && seen.insert(*root) => {
                Some(BlobHead {
                    root: *root,
                    size: *size,
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    mod io {
        use super::super::*;

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("zci-shelf-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create the scratch directory");
            dir
        }

        fn manifest(size: u64) -> SetManifest {
            SetManifest {
                entries: vec![SetEntry::File {
                    path: "f".to_owned(),
                    size,
                    root: [7; 32],
                    executable: false,
                }],
            }
        }

        #[test]
        fn the_release_shelf_keeps_the_two_newest_builds_of_each_channel() {
            let dir = scratch("release");
            let shelf = Shelf::release(&dir);
            for number in [5, 7, 6] {
                shelf.record("r", "dev", number, &manifest(number)).unwrap();
            }
            shelf.record("r", "nightly", 3, &manifest(3)).unwrap();
            assert_eq!(shelf.versions("r", "dev").unwrap(), [7, 6]);
            assert_eq!(shelf.versions("r", "nightly").unwrap(), [3]);
            assert_eq!(shelf.latest("r", "dev").unwrap(), Some(7));
            assert_eq!(shelf.read("r", "dev", 5).unwrap(), None);
            assert_eq!(
                shelf.latest("r", "Dev"),
                Err("\"Dev\" is no channel name".to_owned())
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

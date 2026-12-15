//! The releases the CI's own updater follows: the channel releases of
//! [`RELEASE_REPO`] on this CI's release shelf, read from disk.

use std::path::{Path, PathBuf};

use zeughaus_blobs::Store;
use zeughaus_link::enlist::{SetEntry, SetManifest};
use zeughaus_update::{RELEASE_REPO, Source};

use crate::shelf::Shelf;

pub struct ShelfSource {
    pub state_dir: PathBuf,
}

impl Source for ShelfSource {
    fn latest(&self, channel: &str) -> Result<Option<u64>, String> {
        Shelf::release(&self.state_dir).latest(RELEASE_REPO, channel)
    }

    fn fetch(&self, channel: &str, build: u64, paths: &[String], dir: &Path) -> Result<(), String> {
        let shelf = Shelf::release(&self.state_dir);
        let manifest = shelf
            .read(RELEASE_REPO, channel, build)?
            .ok_or_else(|| format!("no build {build} on {channel} of {RELEASE_REPO}"))?;
        let entries = paths
            .iter()
            .map(|path| {
                manifest
                    .entries
                    .iter()
                    .find(|entry| matches!(entry, SetEntry::File { .. }) && entry.path() == path)
                    .cloned()
                    .ok_or_else(|| format!("no {path} in build {build}"))
            })
            .collect::<Result<_, _>>()?;
        let store = Store::open(&shelf.blobs, true)
            .map_err(|e| format!("cannot open {}: {e}", shelf.blobs.display()))?;
        zeughaus_blobs::unpack(&SetManifest { entries }, &store, dir).map(drop)
    }
}

//! zeughaus-ci: pipelines a repository defines as scripts in its
//! `.zeughaus-ci/` folder, run on the runners that enlist into this process.

mod advice;
mod archive;
mod artifacts;
mod asks;
mod channels;
mod claims;
mod claude;
mod cleanup;
mod cli;
mod config;
mod docs;
mod enlist;
mod event;
mod excerpt;
mod expected;
mod files;
mod forge;
mod header;
mod hook;
mod https;
mod install;
mod manual;
mod onboard;
mod pipeline;
mod reevaluate;
mod release_source;
mod releases;
mod repair;
mod route;
mod runners;
mod scheduler;
mod secrets;
mod serve;
mod service;
mod sessions;
mod shelf;
mod state;
mod streak;
mod transport;

use std::path::{Path, PathBuf};

/// The folder of a repository that holds its CI jobs.
pub const CI_DIR: &str = ".zeughaus-ci";

/// Seconds since the unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Microseconds since the unix epoch.
pub fn now_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

/// The `ci/` directory under the state directory.
pub fn ci_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("ci")
}

fn main() -> std::process::ExitCode {
    cli::main()
}

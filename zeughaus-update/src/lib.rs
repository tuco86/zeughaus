//! The self-updater: a process that follows a release channel and installs
//! what the CI publishes there. `zeughausd serve` and `zeughaus-ci` both use
//! it, each for its own binary ([`Product`]); the editor stages its own
//! builds ([`managed`]).
//!
//! `<state-dir>/update.toml` turns it on; without the file nothing is
//! fetched:
//!
//! ```toml
//! channel = "dev"
//! ```
//!
//! The releases are the CI's channel releases of [`RELEASE_REPO`], which the
//! caller reaches through a [`Source`]: a daemon over its CI's `/releases`,
//! the CI on its own release shelf. One thread asks the source for the
//! newest build of the channel once a minute. A build newer than this
//! binary's own ([`manifest::own_build`]) is fetched into
//! `<state-dir>/updates/<build>/`: its manifest first, checked against the
//! keys compiled in ([`manifest::TRUSTED_KEYS`]) before any other byte of the
//! release is believed, then this host's archive, checked against the size
//! and SHA-256 the manifest gives. The new binary must then answer `version`
//! with the build it was published as, which catches one that cannot load or
//! panics at once. Only then the binary is replaced by a rename of a file
//! written next to it, the replaced one kept as `<binary>.previous`. A daemon
//! also replaces the `zh` installed beside it ([`companion`]), which its
//! workers start, so both run one build. The process then restarts the way
//! the caller's `request_restart` makes it.
//!
//! A build that was installed is on trial (`updates/state.json`): [`boot`]
//! counts its starts, it is confirmed once it has run [`CONFIRM_AFTER`], and
//! its fourth start without that puts the previous build back and refuses
//! the build until a newer one is published. `update rollback` ([`command`])
//! does the same by hand.

mod companion;
#[cfg(unix)]
pub mod editor;
pub mod host;
pub mod managed;
pub mod manifest;
mod replace;
mod state;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::companion::Companions;
use crate::replace::{Replacement, previous_of, replace_all};
use crate::state::{BootAction, STARTS};

/// `<state-dir>/update.toml`.
pub const CONFIG_FILE: &str = "update.toml";

/// The repository whose channel releases every zeughaus updater follows.
pub const RELEASE_REPO: &str = "zeughaus";

/// What one look at a channel over the network may take: a few bytes.
pub const LATEST_LIMIT: Duration = Duration::from_secs(20);

/// What one fetch of release files over the network may take; an archive
/// is a whole build.
pub const DOWNLOAD_LIMIT: Duration = Duration::from_secs(600);

/// Where an updater finds the releases of [`RELEASE_REPO`].
pub trait Source: Send {
    /// The newest build on `channel`, `None` while none is published.
    fn latest(&self, channel: &str) -> Result<Option<u64>, String>;
    /// Writes the files `paths` of `build` into `dir` under their names.
    fn fetch(&self, channel: &str, build: u64, paths: &[String], dir: &Path) -> Result<(), String>;
}

/// The wait before the first look, so that a process that has just started,
/// or restarted into an update, is serving before it begins a download.
const FIRST_LOOK: Duration = Duration::from_secs(10);

/// The time between two looks at the channel.
const INTERVAL: Duration = Duration::from_secs(60);

/// How long an installed build runs before it is trusted. A build that is
/// started again before that has not come up.
pub const CONFIRM_AFTER: Duration = Duration::from_secs(120);

/// What the new binary's `version` may take.
const PREFLIGHT_LIMIT: Duration = Duration::from_secs(30);

/// The binary an updater replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    /// `zeughausd`, and the command-line client installed beside it.
    Daemon,
    /// `zeughaus-ci` alone.
    Ci,
}

impl Product {
    /// The binary's name without the platform's suffix.
    pub fn binary(self) -> &'static str {
        match self {
            Product::Daemon => "zeughausd",
            Product::Ci => "zeughaus-ci",
        }
    }

    /// The binary's file name in an archive and on disk.
    pub fn file_name(self) -> String {
        format!("{}{}", self.binary(), std::env::consts::EXE_SUFFIX)
    }
}

/// `[a-z0-9][a-z0-9-]*`: a channel names a release line of a repository at
/// the CI.
fn valid_channel(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateConfig {
    /// The release channel followed.
    channel: String,
}

impl UpdateConfig {
    fn parse(text: &str) -> Result<UpdateConfig, String> {
        let config: UpdateConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        if !valid_channel(&config.channel) {
            return Err(format!(
                "channel `{}` must match [a-z0-9][a-z0-9-]*",
                config.channel
            ));
        }
        Ok(config)
    }
}

/// `Ok(None)` when there is no `update.toml`: this host does not update.
/// An error names the file.
fn load(state_dir: &Path) -> Result<Option<UpdateConfig>, String> {
    let path = state_dir.join(CONFIG_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    UpdateConfig::parse(&text)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The hook that writes a profile's install files from the unpacked release
/// it is given (`install.toml` names the profile).
pub type Refresh = Box<dyn FnOnce(&Path) + Send>;

/// Starts the updater's thread. Once per build it writes the host's install
/// files from that build's release (`refresh`); it confirms a build on trial
/// once it has run [`CONFIRM_AFTER`], with or without `update.toml`, and
/// follows the channel that file names at `source`.
///
/// `exe` is this binary's path as resolved at start, the file an update
/// replaces. `may_restart` says whether an update may begin now (it ends in
/// a restart); `request_restart` asks the process to restart into the build
/// just installed.
pub fn start(
    state_dir: &Path,
    exe: PathBuf,
    product: Product,
    source: Box<dyn Source>,
    may_restart: Box<dyn Fn() -> bool + Send>,
    request_restart: Box<dyn Fn() + Send>,
    refresh: Refresh,
) {
    let started = Instant::now();
    let own = manifest::own_build();
    let config = load(state_dir).unwrap_or_else(|e| {
        eprintln!("[update] {e}");
        None
    });
    let updater = config.and_then(|config| {
        let Some(platform) = manifest::host_platform() else {
            eprintln!(
                "[update] no release is built for {} on {}; not updating",
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            return None;
        };
        eprintln!("[update] following {}, running build {own}", config.channel);
        Some(Updater {
            config,
            source,
            platform,
            work: state_dir.join("updates"),
            state_dir: state_dir.to_path_buf(),
            exe,
            product,
            keys: manifest::TRUSTED_KEYS.to_vec(),
            own,
            may_restart,
            request_restart,
        })
    });
    let state_dir = state_dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("zeughaus-update".into())
        .spawn(move || {
            refresh_once(&state_dir, own, refresh);
            // A build on trial is confirmed before anything replaces it: the
            // previous build kept for its rollback must be one that ran.
            let trial = matches!(
                state::load(&state_dir),
                Ok(Some(state)) if own != 0 && state.installed == own && !state.confirmed
            );
            if trial {
                std::thread::sleep(CONFIRM_AFTER.saturating_sub(started.elapsed()));
                confirm(&state_dir, own);
            }
            if let Some(updater) = updater {
                if !trial {
                    std::thread::sleep(FIRST_LOOK);
                }
                updater.run();
            }
        });
    if let Err(e) = spawned {
        eprintln!("[update] cannot start: {e}");
    }
}

/// Runs `refresh` with the release of `own`, the first time `own` runs after
/// the updater installed it on a host that `install` set up. Its release
/// stays under `updates/<own>/` for this.
fn refresh_once(state_dir: &Path, own: u64, refresh: Refresh) {
    if own == 0 || !state_dir.join(host::INSTALL_FILE).exists() {
        return;
    }
    let due = matches!(
        state::load(state_dir),
        Ok(Some(state)) if state.installed == own && state.refreshed != own
    );
    let Some(platform) = manifest::host_platform().filter(|_| due) else {
        return;
    };
    let from = state_dir
        .join("updates")
        .join(own.to_string())
        .join("staging")
        .join(manifest::stem(env!("CARGO_PKG_VERSION"), platform));
    if from.is_dir() {
        refresh(&from);
    } else {
        eprintln!(
            "[install] no release of build {own} at {}; install files left as they are",
            from.display()
        );
    }
    let recorded = state::modify(state_dir, |state| {
        state.refreshed = own;
        (true, ())
    });
    if let Err(e) = recorded {
        eprintln!("[update] {e}");
    }
}

/// Marks `own` as come up, if it is the build on trial.
fn confirm(state_dir: &Path, own: u64) {
    let confirmed = state::modify(state_dir, |state| {
        let now = state.installed == own && !state.confirmed;
        state.confirmed |= now;
        (now, now)
    });
    match confirmed {
        Ok(true) => eprintln!("[update] build {own} confirmed"),
        Ok(false) => {}
        Err(e) => eprintln!("[update] {e}"),
    }
}

/// The check a process makes once at start, before it serves: another start
/// of a build on trial is counted, and the fourth puts the previous build
/// back and starts that one in place of this process (unix), or ends this
/// process for its supervisor to start it (Windows).
pub fn boot(state_dir: &Path, exe: &Path, product: Product) {
    match boot_restore(state_dir, exe, product, manifest::own_build()) {
        Ok(false) => {}
        Ok(true) => reexec(exe),
        Err(e) => eprintln!("[update] {e}"),
    }
}

/// [`boot`] without the exec: `Ok(true)` when the previous build was put
/// back and must be started.
fn boot_restore(state_dir: &Path, exe: &Path, product: Product, own: u64) -> Result<bool, String> {
    let found = state::load(state_dir)?;
    match state::boot_action(found.as_ref(), own) {
        BootAction::Nothing => Ok(false),
        BootAction::Count => {
            state::modify(state_dir, |state| {
                state.starts += 1;
                (true, ())
            })?;
            Ok(false)
        }
        BootAction::RollBack => {
            if !previous_of(exe).exists() {
                eprintln!(
                    "[update] build {own} did not come up {STARTS} times and there is no \
                     previous build"
                );
                return Ok(false);
            }
            let back = roll_back(state_dir, exe, product, own)?;
            eprintln!(
                "[update] build {} did not come up {STARTS} times; back to build {}",
                back.from, back.to
            );
            Ok(true)
        }
    }
}

/// What a rollback put back.
struct RolledBack {
    /// The build that was replaced, now refused.
    from: u64,
    /// The build that is in place again.
    to: u64,
}

/// Puts every `<target>.previous` back and records it: the build that was
/// installed is refused, the previous one is installed and confirmed.
fn roll_back(
    state_dir: &Path,
    exe: &Path,
    product: Product,
    own: u64,
) -> Result<RolledBack, String> {
    if !previous_of(exe).exists() {
        return Err("no previous build to go back to".into());
    }
    replace::restore(exe)?;
    Companions::find(product, exe).restore();
    state::modify(state_dir, |state| {
        let from = if state.installed != 0 {
            state.installed
        } else {
            own
        };
        let to = state.previous;
        state.refused = (from != 0).then_some(from);
        state.installed = to;
        state.previous = 0;
        state.confirmed = true;
        state.starts = 0;
        (true, RolledBack { from, to })
    })
}

/// Replaces this process with `exe`, same arguments; where that cannot be
/// done, ends it for the supervisor to start `exe` again.
fn reexec(exe: &Path) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = Command::new(exe).args(std::env::args_os().skip(1)).exec();
        eprintln!("[update] cannot start {}: {e}", exe.display());
    }
    #[cfg(not(unix))]
    let _ = exe;
    std::process::exit(1)
}

/// `update status` and `update rollback`: the answer to print, or why not.
pub fn command(
    args: &[String],
    state_dir: &Path,
    exe: &Path,
    product: Product,
) -> Result<String, String> {
    match args {
        [command] if command == "status" => Ok(status(state_dir, manifest::own_build())),
        [command] if command == "rollback" => {
            let back = roll_back(state_dir, exe, product, manifest::own_build())?;
            let profile = host::load(state_dir).ok().flatten().map(|c| c.profile);
            Ok(format!(
                "rolled back to build {}; restart the service to run it: {}",
                back.to,
                host::restart_hint(profile.as_deref())
            ))
        }
        _ => Err("usage: update status|rollback".into()),
    }
}

fn status(state_dir: &Path, own: u64) -> String {
    let following = match load(state_dir) {
        Ok(Some(config)) => format!("following {}", config.channel),
        Ok(None) => format!("not following a channel (no {CONFIG_FILE})"),
        Err(e) => e,
    };
    let dash = |n: u64| {
        if n == 0 {
            "-".to_owned()
        } else {
            n.to_string()
        }
    };
    let (trial, refused) = match state::load(state_dir) {
        Ok(state) => {
            let state = state.unwrap_or_default();
            let trust = if state.confirmed {
                "confirmed".to_owned()
            } else {
                format!("unconfirmed, {} starts", state.starts)
            };
            (
                format!(
                    "installed {}, previous {}, {trust}",
                    dash(state.installed),
                    dash(state.previous)
                ),
                format!("refused {}", state.refused.map_or_else(|| "-".into(), dash)),
            )
        }
        Err(e) => (e, "refused -".to_owned()),
    };
    format!(
        "{following}\nrunning build {} ({})\n{trial}\n{refused}",
        dash(own),
        env!("CARGO_PKG_VERSION")
    )
}

struct Updater {
    config: UpdateConfig,
    /// Where the channel's releases come from.
    source: Box<dyn Source>,
    /// What the release calls this host.
    platform: &'static str,
    /// `<state-dir>/updates`: one directory per build being installed.
    work: PathBuf,
    state_dir: PathBuf,
    /// This process's own binary, the file an update replaces.
    exe: PathBuf,
    product: Product,
    /// The keys a manifest may be signed by.
    keys: Vec<[u8; 32]>,
    /// The build this binary was made by; 0 when the CI did not make it.
    own: u64,
    may_restart: Box<dyn Fn() -> bool + Send>,
    request_restart: Box<dyn Fn() + Send>,
}

/// Why an attempt at a build ended without it installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// The source did not hand the files over (the CI restarting, a
    /// connection lost): the next look tries again.
    Fetch(String),
    /// The build or its install failed, as it would a minute later.
    Build(String),
}

impl From<String> for Failed {
    fn from(message: String) -> Failed {
        Failed::Build(message)
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Fetch(message) | Failed::Build(message) => f.write_str(message),
        }
    }
}

/// What the looks at the channel remember from one to the next.
#[derive(Debug, Default)]
struct Looks {
    /// The build the last finished attempt was for, installed or failed: a
    /// restart that fails leaves this image running at its old build
    /// number, and a build that failed would fail the same way a minute
    /// later.
    attempted: Option<u64>,
    /// The build whose files the source did not hand over, said once.
    unfetched: Option<u64>,
    /// Said once per outage, not once a minute.
    unreachable: bool,
}

impl Updater {
    fn run(self) {
        let mut looks = Looks::default();
        loop {
            self.look(&mut looks);
            std::thread::sleep(INTERVAL);
        }
    }

    /// One look at the channel, and the attempt at a build it calls for.
    fn look(&self, looks: &mut Looks) {
        let latest = match self.latest() {
            Ok(latest) => latest,
            Err(e) => {
                if !looks.unreachable {
                    eprintln!("[update] {e}");
                }
                looks.unreachable = true;
                return;
            }
        };
        looks.unreachable = false;
        let Some(latest) = latest.filter(|&latest| latest > self.own) else {
            return;
        };
        if looks.attempted == Some(latest) {
            return;
        }
        // A build rolled back here stays out until a newer one is published.
        let refused = state::load(&self.state_dir)
            .ok()
            .flatten()
            .and_then(|s| s.refused);
        if refused == Some(latest) || !(self.may_restart)() {
            return;
        }
        match self.update(latest) {
            Ok(()) => looks.attempted = Some(latest),
            Err(Failed::Build(e)) => {
                eprintln!("[update] build {latest}: {e}");
                looks.attempted = Some(latest);
            }
            Err(Failed::Fetch(e)) => {
                if looks.unfetched != Some(latest) {
                    eprintln!("[update] build {latest}: {e}; the next look tries again");
                }
                looks.unfetched = Some(latest);
            }
        }
    }

    /// The newest build of the channel, `None` while none is published.
    fn latest(&self) -> Result<Option<u64>, String> {
        self.source.latest(&self.config.channel)
    }

    /// One attempt at `build`, to its end: installed and the restarts asked
    /// for, or removed again.
    fn update(&self, build: u64) -> Result<(), Failed> {
        let version = match self.install(build) {
            Ok(version) => version,
            Err(e) => {
                let _ = std::fs::remove_dir_all(self.work.join(build.to_string()));
                return Err(e);
            }
        };
        let own = self.own;
        let recorded = state::modify(&self.state_dir, |state| {
            state.installed = build;
            state.previous = own;
            state.starts = 0;
            state.confirmed = false;
            (true, ())
        });
        if let Err(e) = recorded {
            eprintln!("[update] {e}");
        }
        self.prune(&[build, own]);
        eprintln!("[update] installed build {build} ({version}); restarting");
        (self.request_restart)();
        Ok(())
    }

    /// Fetches, checks and installs `build`, and answers its version.
    /// Nothing outside `updates/` changes until every check has passed.
    fn install(&self, build: u64) -> Result<String, Failed> {
        let dir = self.work.join(build.to_string());
        // What an attempt cut short by a restart left.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let channel = &self.config.channel;
        let signed = [
            manifest::MANIFEST_FILE.to_owned(),
            manifest::SIGNATURE_FILE.to_owned(),
        ];
        self.source
            .fetch(channel, build, &signed, &dir)
            .map_err(Failed::Fetch)?;
        let manifest = manifest::verified(&dir, &self.keys, build, channel)?;
        let artifact = manifest.artifact(self.platform)?;
        self.source
            .fetch(channel, build, std::slice::from_ref(&artifact.file), &dir)
            .map_err(Failed::Fetch)?;
        let archive = dir.join(&artifact.file);
        artifact.check(&archive)?;

        let top = unpack(&archive, &dir, &manifest.version, self.platform)?;
        let binary = top.join(self.product.file_name());
        preflight(
            &binary,
            self.product.binary(),
            &format!("{} build {build}", manifest.version),
            &dir,
        )?;

        let mut replacements = vec![Replacement::new(binary, self.exe.clone(), false)];
        replacements.extend(Companions::find(self.product, &self.exe).replacement(&top));
        replace_all(&replacements)?;
        Ok(manifest.version)
    }

    /// Removes every directory under `updates/` but those of `keep`: the
    /// builds that failed and the ones that were replaced. Files stay.
    fn prune(&self, keep: &[u64]) {
        let keep: Vec<String> = keep.iter().map(u64::to_string).collect();
        let Ok(entries) = std::fs::read_dir(&self.work) else {
            return;
        };
        for entry in entries.flatten() {
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let kept = keep.iter().any(|name| entry.file_name() == name.as_str());
            if is_dir && !kept {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Runs `<binary> version` and wants `expected` back within
/// [`PREFLIGHT_LIMIT`]. Its output goes to files under `scratch`, so a
/// binary that writes much cannot block on a full pipe.
fn preflight(binary: &Path, name: &str, expected: &str, scratch: &Path) -> Result<(), String> {
    let fail = |detail: String| format!("the new {name} does not start: {detail}");
    let out_path = scratch.join("preflight.out");
    let err_path = scratch.join("preflight.err");
    let create = |path: &Path| {
        std::fs::File::create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))
    };
    let mut child = Command::new(binary)
        .arg("version")
        .stdin(Stdio::null())
        .stdout(create(&out_path)?)
        .stderr(create(&err_path)?)
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let deadline = Instant::now() + PREFLIGHT_LIMIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(format!(
                    "timed out after {} s",
                    PREFLIGHT_LIMIT.as_secs()
                )));
            }
            Err(e) => return Err(fail(e.to_string())),
        }
    };
    let stdout = String::from_utf8_lossy(&std::fs::read(&out_path).unwrap_or_default())
        .trim()
        .to_owned();
    if status.success() && stdout == expected {
        return Ok(());
    }
    let mut stderr = std::fs::read(&err_path).unwrap_or_default();
    stderr.truncate(200);
    let stderr = String::from_utf8_lossy(&stderr);
    let stderr = stderr.trim();
    Err(fail(if !status.success() {
        format!("{status}: {stderr}")
    } else {
        format!("it reports {stdout:?}, not {expected:?}")
    }))
}

/// Unpacks `archive` into `<dir>/staging` and answers the release's top
/// directory, `zeughaus-<version>-<platform>/`.
fn unpack(archive: &Path, dir: &Path, version: &str, platform: &str) -> Result<PathBuf, String> {
    let staging = dir.join("staging");
    extract(archive, &staging)?;
    let stem = manifest::stem(version, platform);
    let top = staging.join(&stem);
    if !top.is_dir() {
        return Err(format!("the archive has no {stem}/ directory"));
    }
    Ok(top)
}

/// Unpacks `archive` into `into`. `tar` finds out what the archive is: GNU
/// tar and bsdtar read a gzipped tar, and Windows' `tar.exe` (bsdtar) a zip.
fn extract(archive: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| format!("cannot create {}: {e}", into.display()))?;
    let output = Command::new("tar")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .output()
        .map_err(|e| format!("cannot run tar: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("tar: {}", stderr_of(&output)))
    }
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn stderr_of(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let text = text.trim();
    if text.is_empty() {
        format!("{}", output.status)
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_refuses_what_it_does_not_know() {
        for bad in [
            "",
            "url = \"https://example.org\"",
            "channel = \"Dev\"",
            "channel = \"a/b\"",
            "channel = \"dev\"\nurl = \"https://example.org\"",
            "channel = \"dev\"\nmirror = \"x\"",
            "channel = 3",
        ] {
            assert!(UpdateConfig::parse(bad).is_err(), "{bad:?}");
        }
    }

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`). The fixture's binaries are
    /// shell scripts, so unix only.
    #[cfg(unix)]
    mod io {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        use crate::manifest::{Artifact, Manifest};
        use crate::replace::{replace_aside, restore_aside};
        use crate::state::State;

        const SEED: [u8; 32] = [7; 32];

        const OTHER: [u8; 32] = [9; 32];

        const CHANNEL: &str = "dev";

        const PLATFORM: &str = "linux-amd64";

        const VERSION: &str = "1.2.3";

        /// Releases laid out as the CI's shelf holds them:
        /// `<root>/<channel>/<build>/<file>`, the newest build the highest.
        struct DirSource {
            root: PathBuf,
        }

        impl Source for DirSource {
            fn latest(&self, channel: &str) -> Result<Option<u64>, String> {
                let builds = match std::fs::read_dir(self.root.join(channel)) {
                    Ok(builds) => builds,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e.to_string()),
                };
                Ok(builds
                    .flatten()
                    .filter_map(|build| build.file_name().to_str()?.parse().ok())
                    .max())
            }

            fn fetch(
                &self,
                channel: &str,
                build: u64,
                paths: &[String],
                dir: &Path,
            ) -> Result<(), String> {
                let from = self.root.join(channel).join(build.to_string());
                for path in paths {
                    std::fs::copy(from.join(path), dir.join(path))
                        .map_err(|e| format!("no {path} in build {build}: {e}"))?;
                }
                Ok(())
            }
        }

        /// The releases of a channel, a daemon with the editor and client
        /// beside it, and a state directory in one temporary directory that
        /// removes itself.
        struct Fixture {
            root: PathBuf,
        }

        impl Fixture {
            fn new(tag: &str) -> Fixture {
                let root = std::env::temp_dir()
                    .join(format!("zeughaus-update-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(root.join("bin")).unwrap();
                std::fs::write(root.join("bin/zeughausd"), "old runner").unwrap();
                std::fs::write(root.join("bin/zeughaus"), "old editor").unwrap();
                std::fs::write(root.join("bin/zh"), "old cli").unwrap();
                let root = std::fs::canonicalize(&root).unwrap();
                Fixture { root }
            }

            fn path(&self, relative: &str) -> PathBuf {
                self.root.join(relative)
            }

            fn text(&self, relative: &str) -> String {
                std::fs::read_to_string(self.path(relative)).unwrap()
            }

            fn state_dir(&self) -> PathBuf {
                self.path("state")
            }

            fn state(&self) -> State {
                state::load(&self.state_dir()).unwrap().unwrap()
            }

            /// What a platform job outputs: `zeughaus-<v>-<platform>/` with a
            /// daemon that says it is build `reports`, an editor, a client
            /// and a licence, packed.
            fn archive(&self, reports: u64) -> PathBuf {
                let stem = manifest::stem(VERSION, PLATFORM);
                let pack = self.path("pack");
                let top = pack.join(&stem);
                std::fs::create_dir_all(&top).unwrap();
                let runner = top.join("zeughausd");
                std::fs::write(
                    &runner,
                    format!(
                        "#!/bin/sh\n# new runner\n[ \"$1\" = version ] && echo '{VERSION} build {reports}'\n"
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
                std::fs::write(top.join("zeughaus"), "new editor").unwrap();
                std::fs::write(top.join("zh"), "new cli").unwrap();
                std::fs::write(top.join("LICENSE-MIT"), "licence").unwrap();
                let archive = self.path(&manifest::archive_name(VERSION, PLATFORM));
                let packed = Command::new("tar")
                    .arg("-czf")
                    .arg(&archive)
                    .arg("-C")
                    .arg(&pack)
                    .arg(&stem)
                    .status()
                    .unwrap();
                assert!(packed.success());
                archive
            }

            /// The manifest of `archive` as build `build` of the channel.
            fn manifest(&self, build: u64, archive: &Path) -> Manifest {
                Manifest {
                    format: manifest::FORMAT,
                    channel: CHANNEL.into(),
                    build,
                    version: VERSION.into(),
                    sha: "0123456789abcdef0123456789abcdef01234567".into(),
                    artifacts: vec![Artifact::of_file(PLATFORM, archive).unwrap()],
                }
            }

            /// Lays `manifest`, signed by `signer`, and `archive` out as build
            /// `build` of the channel, the way the CI keeps a release.
            fn publish(&self, build: u64, manifest: &Manifest, signer: &[u8; 32], archive: &Path) {
                let dir = self.path("site").join(CHANNEL).join(build.to_string());
                std::fs::create_dir_all(&dir).unwrap();
                let json = manifest.to_json();
                std::fs::write(dir.join("manifest.json"), &json).unwrap();
                std::fs::write(dir.join("manifest.sig"), manifest::sign(signer, &json)).unwrap();
                std::fs::copy(archive, dir.join(archive.file_name().unwrap())).unwrap();
            }

            /// Build `build` of the channel, correct and signed by the trusted
            /// key.
            fn publish_build(&self, build: u64) -> PathBuf {
                let archive = self.archive(build);
                self.publish(build, &self.manifest(build, &archive), &SEED, &archive);
                archive
            }

            fn updater(&self) -> Updater {
                Updater {
                    config: UpdateConfig {
                        channel: CHANNEL.into(),
                    },
                    source: Box::new(DirSource {
                        root: self.path("site"),
                    }),
                    platform: PLATFORM,
                    work: self.path("state/updates"),
                    state_dir: self.state_dir(),
                    exe: self.path("bin/zeughausd"),
                    product: Product::Daemon,
                    keys: vec![manifest::public_key(&SEED)],
                    own: 3,
                    may_restart: Box::new(|| true),
                    request_restart: Box::new(|| {}),
                }
            }

            fn runner_is_new(&self) -> bool {
                self.text("bin/zeughausd").contains("# new runner")
            }

            /// Nothing the update was to replace has changed.
            fn assert_untouched(&self) {
                assert_eq!(self.text("bin/zeughausd"), "old runner");
                assert_eq!(self.text("bin/zeughaus"), "old editor");
                assert_eq!(self.text("bin/zh"), "old cli");
                assert!(!self.path("bin/zeughausd.new").exists());
                assert!(!self.path("bin/zeughaus.new").exists());
                assert!(!self.path("bin/zh.new").exists());
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn a_published_build_replaces_the_runner() {
            let fx = Fixture::new("runner");
            fx.publish_build(7);
            let updater = fx.updater();
            assert_eq!(updater.latest(), Ok(Some(7)));

            let version = updater.install(7).unwrap();
            assert_eq!(version, VERSION);
            assert!(fx.runner_is_new());
            let mode = std::fs::metadata(fx.path("bin/zeughausd"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
            assert!(!fx.path("bin/zeughausd.new").exists());
            // What was downloaded stays until the next update prunes it.
            assert!(fx.path("state/updates/7/manifest.json").is_file());
            assert!(
                fx.path("state/updates/7/staging")
                    .join(manifest::stem(VERSION, PLATFORM))
                    .is_dir()
            );
        }

        #[test]
        fn a_published_build_keeps_the_previous_one() {
            let fx = Fixture::new("previous");
            fx.publish_build(7);
            fx.updater().update(7).unwrap();
            assert!(fx.runner_is_new());
            assert_eq!(fx.text("bin/zeughausd.previous"), "old runner");
            let state = fx.state();
            assert_eq!((state.installed, state.previous), (7, 3));
            assert_eq!((state.starts, state.confirmed), (0, false));
        }

        #[test]
        fn the_client_beside_the_daemon_is_replaced_with_it_and_the_editor_is_not() {
            let fx = Fixture::new("client");
            fx.publish_build(7);
            fx.updater().install(7).unwrap();
            assert_eq!(fx.text("bin/zh"), "new cli");
            assert_eq!(fx.text("bin/zh.previous"), "old cli");
            assert!(fx.runner_is_new());
            assert!(!fx.path("bin/zh.new").exists());
            // The editor updates itself.
            assert_eq!(fx.text("bin/zeughaus"), "old editor");
            assert!(!fx.path("bin/zeughaus.previous").exists());

            // Without the client beside it only the daemon is installed.
            let fx = Fixture::new("no-client");
            std::fs::remove_file(fx.path("bin/zh")).unwrap();
            fx.publish_build(7);
            fx.updater().install(7).unwrap();
            assert!(fx.runner_is_new());
            assert!(!fx.path("bin/zh").exists());
        }

        #[test]
        fn three_unconfirmed_starts_roll_back() {
            let fx = Fixture::new("rollback");
            fx.publish_build(7);
            fx.updater().update(7).unwrap();
            let exe = fx.path("bin/zeughausd");
            let boot = || boot_restore(&fx.state_dir(), &exe, Product::Daemon, 7);
            for starts in 1..=STARTS {
                assert_eq!(boot(), Ok(false));
                assert_eq!(fx.state().starts, starts);
                assert!(fx.runner_is_new());
            }

            assert_eq!(boot(), Ok(true));
            assert_untouched_after_rollback(&fx);
            let state = fx.state();
            assert_eq!(state.refused, Some(7));
            assert_eq!((state.installed, state.previous), (3, 0));
            assert!(state.confirmed);

            // Build 3 is not on trial: its starts are not counted.
            assert_eq!(
                boot_restore(&fx.state_dir(), &exe, Product::Daemon, 3),
                Ok(false)
            );
            assert_eq!(fx.state().starts, 0);
        }

        fn assert_untouched_after_rollback(fx: &Fixture) {
            assert_eq!(fx.text("bin/zeughausd"), "old runner");
            assert_eq!(fx.text("bin/zeughaus"), "old editor");
            assert_eq!(fx.text("bin/zh"), "old cli");
            assert!(!fx.path("bin/zeughausd.previous").exists());
            assert!(!fx.path("bin/zeughaus.previous").exists());
            assert!(!fx.path("bin/zh.previous").exists());
        }

        #[test]
        fn a_rollback_by_hand_names_the_restart_and_cannot_repeat() {
            let fx = Fixture::new("rollback-command");
            fx.publish_build(7);
            fx.updater().update(7).unwrap();
            let exe = fx.path("bin/zeughausd");
            let rollback = || command(&["rollback".into()], &fx.state_dir(), &exe, Product::Daemon);
            let answer = rollback().unwrap();
            assert!(answer.starts_with("rolled back to build 3;"), "{answer}");
            assert!(answer.ends_with("restart it"), "{answer}");
            assert_untouched_after_rollback(&fx);
            assert_eq!(fx.state().refused, Some(7));

            assert_eq!(rollback(), Err("no previous build to go back to".into()));
            assert!(command(&["sideways".into()], &fx.state_dir(), &exe, Product::Daemon).is_err());
        }

        #[test]
        fn a_refused_build_is_not_installed_again() {
            let fx = Fixture::new("refused");
            fx.publish_build(7);
            let refused = State {
                refused: Some(7),
                ..State::default()
            };
            state::save(&fx.state_dir(), &refused).unwrap();
            let updater = fx.updater();
            let mut looks = Looks::default();
            updater.look(&mut looks);
            fx.assert_untouched();
            assert!(!fx.path("state/updates/7").exists());

            // A newer build is tried as any other.
            fx.publish_build(8);
            updater.look(&mut looks);
            assert!(fx.runner_is_new());
            assert_eq!(fx.state().installed, 8);
        }

        #[test]
        fn nothing_is_attempted_while_a_restart_may_not_happen() {
            let fx = Fixture::new("busy");
            fx.publish_build(7);
            let mut updater = fx.updater();
            updater.may_restart = Box::new(|| false);
            let mut looks = Looks::default();
            updater.look(&mut looks);
            fx.assert_untouched();
            assert_eq!(looks.attempted, None);
        }

        #[test]
        fn a_build_whose_files_did_not_arrive_is_fetched_again_at_the_next_look() {
            let fx = Fixture::new("unfetched");
            let archive = fx.publish_build(7);
            let published = fx
                .path("site")
                .join(CHANNEL)
                .join("7")
                .join(archive.file_name().unwrap());
            let held = fx.path("held-archive");
            std::fs::rename(&published, &held).unwrap();
            let updater = fx.updater();
            let mut looks = Looks::default();
            updater.look(&mut looks);
            fx.assert_untouched();
            assert_eq!((looks.attempted, looks.unfetched), (None, Some(7)));

            // The CI serves the archive again, as after its own restart.
            std::fs::rename(&held, &published).unwrap();
            updater.look(&mut looks);
            assert!(fx.runner_is_new());
            assert_eq!(looks.attempted, Some(7));
        }

        #[test]
        fn a_build_that_fails_its_checks_is_not_tried_again() {
            let fx = Fixture::new("given-up");
            let archive = fx.archive(7);
            fx.publish(7, &fx.manifest(7, &archive), &OTHER, &archive);
            let mut looks = Looks::default();
            fx.updater().look(&mut looks);
            assert_eq!(looks.attempted, Some(7));
            fx.assert_untouched();
        }

        #[test]
        fn a_build_that_does_not_report_itself_installs_nothing() {
            let fx = Fixture::new("preflight");
            let archive = fx.archive(6);
            fx.publish(7, &fx.manifest(7, &archive), &SEED, &archive);
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("the new zeughausd does not start"), "{err}");
            assert!(err.contains("build 6"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_windows_style_replace_renames_the_running_file_aside() {
            let fx = Fixture::new("aside");
            let target = fx.path("bin/zeughausd");
            let staged = fx.path("bin/zeughausd.new");
            let previous = previous_of(&target);
            std::fs::write(&staged, "new runner").unwrap();
            std::fs::write(&previous, "older runner").unwrap();

            replace_aside(&staged, &target, &previous, false).unwrap();
            assert_eq!(fx.text("bin/zeughausd"), "new runner");
            assert_eq!(fx.text("bin/zeughausd.previous"), "old runner");
            assert!(!staged.exists());

            // Nothing to put in place: both builds stay as they are.
            assert!(replace_aside(&staged, &target, &previous, false).is_err());
            assert_eq!(fx.text("bin/zeughausd"), "new runner");
            assert_eq!(fx.text("bin/zeughausd.previous"), "old runner");

            restore_aside(&target, &previous).unwrap();
            assert_eq!(fx.text("bin/zeughausd"), "old runner");
            assert!(!previous.exists());
            assert!(!fx.path("bin/zeughausd.failed").exists());
        }

        #[test]
        fn an_older_build_a_process_still_runs_is_parked_not_in_the_way() {
            let fx = Fixture::new("parked");
            let target = fx.path("bin/zeughausd");
            let staged = fx.path("bin/zeughausd.new");
            let previous = previous_of(&target);
            std::fs::write(&previous, "older runner").unwrap();
            // What a shim of that build still runs from: removing fails, a
            // rename does not, as for a running Windows executable.
            let older = fx.path("bin/zeughausd.previous.old");
            std::fs::create_dir_all(older.join("held")).unwrap();
            std::fs::write(&staged, "new runner").unwrap();

            replace_aside(&staged, &target, &previous, false).unwrap();
            assert_eq!(fx.text("bin/zeughausd"), "new runner");
            assert_eq!(fx.text("bin/zeughausd.previous"), "old runner");
            let parked = |fx: &Fixture| -> Vec<PathBuf> {
                std::fs::read_dir(fx.path("bin"))
                    .unwrap()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("zeughausd.previous.old.")
                    })
                    .collect()
            };
            let held = parked(&fx);
            assert_eq!(held.len(), 1, "{held:?}");
            assert!(held[0].join("held").is_dir());

            // Once nothing runs from it, the next replace removes it.
            std::fs::remove_dir_all(&held[0]).unwrap();
            std::fs::write(&held[0], "older runner, no longer held").unwrap();
            std::fs::write(&staged, "newer runner").unwrap();
            replace_aside(&staged, &target, &previous, false).unwrap();
            assert_eq!(fx.text("bin/zeughausd"), "newer runner");
            assert!(parked(&fx).is_empty(), "{:?}", parked(&fx));
        }

        #[test]
        fn a_release_signed_by_another_key_installs_nothing() {
            let fx = Fixture::new("foreign");
            let archive = fx.archive(7);
            fx.publish(7, &fx.manifest(7, &archive), &OTHER, &archive);
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("no trusted key"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_tampered_archive_installs_nothing() {
            let fx = Fixture::new("tampered");
            let archive = fx.publish_build(7);
            let name = archive.file_name().unwrap();
            let published = fx.path("site/dev/7").join(name);

            // Same size, other bytes.
            let mut bytes = std::fs::read(&published).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            std::fs::write(&published, &bytes).unwrap();
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("sha256"), "{err}");
            fx.assert_untouched();

            // Another size.
            bytes.push(0);
            std::fs::write(&published, &bytes).unwrap();
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("bytes"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_manifest_that_is_not_for_this_build_and_channel_installs_nothing() {
            let fx = Fixture::new("mismatch");
            let archive = fx.archive(7);
            // An old release served as a new one.
            fx.publish(7, &fx.manifest(5, &archive), &SEED, &archive);
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("build 5"), "{err}");
            fx.assert_untouched();

            let mut other = fx.manifest(7, &archive);
            other.channel = "nightly".into();
            fx.publish(7, &other, &SEED, &archive);
            let err = fx.updater().install(7).err().unwrap().to_string();
            assert!(err.contains("channel nightly"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_release_without_this_platform_installs_nothing() {
            let fx = Fixture::new("platform");
            fx.publish_build(7);
            let mut updater = fx.updater();
            updater.platform = "darwin-arm64";
            let err = updater.install(7).err().unwrap().to_string();
            assert!(err.contains("no archive for darwin-arm64"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_release_that_is_not_there_installs_nothing() {
            let fx = Fixture::new("missing");
            let updater = fx.updater();
            assert_eq!(updater.latest(), Ok(None));
            assert!(matches!(updater.install(7), Err(Failed::Fetch(_))));
            fx.assert_untouched();
        }

        #[test]
        fn a_failed_attempt_leaves_nothing_under_updates() {
            let fx = Fixture::new("failed");
            let archive = fx.archive(7);
            fx.publish(7, &fx.manifest(7, &archive), &OTHER, &archive);
            assert!(matches!(fx.updater().update(7), Err(Failed::Build(_))));
            assert!(!fx.path("state/updates/7").exists());
            fx.assert_untouched();
        }

        #[test]
        fn only_the_installed_and_the_running_build_stay_under_updates() {
            let fx = Fixture::new("prune");
            let updates = fx.path("state/updates");
            for build in ["3", "5", "6", "7"] {
                std::fs::create_dir_all(updates.join(build).join("staging")).unwrap();
            }
            std::fs::write(updates.join("state.json"), "{}").unwrap();

            fx.updater().prune(&[7, 3]);
            assert!(updates.join("7/staging").is_dir());
            assert!(updates.join("3/staging").is_dir());
            assert!(!updates.join("5").exists());
            assert!(!updates.join("6").exists());
            assert!(updates.join("state.json").is_file());
        }

        #[test]
        fn a_replacement_is_all_or_nothing() {
            let fx = Fixture::new("all-or-nothing");
            std::fs::write(fx.path("first-new"), "first").unwrap();
            let replacements = [
                Replacement::new(fx.path("first-new"), fx.path("bin/zeughausd"), false),
                // Nothing to write the second one from.
                Replacement::new(fx.path("no-such-file"), fx.path("bin/zeughaus"), false),
            ];
            let err = replace_all(&replacements).unwrap_err();
            assert!(err.contains("no-such-file"), "{err}");
            fx.assert_untouched();
        }

        #[test]
        fn a_missing_config_means_no_updater_and_a_bad_one_names_its_file() {
            let fx = Fixture::new("config");
            assert!(load(&fx.root).unwrap().is_none());
            std::fs::write(fx.path(CONFIG_FILE), "channel = [").unwrap();
            let err = load(&fx.root).unwrap_err();
            assert!(
                err.starts_with(&fx.path(CONFIG_FILE).display().to_string()),
                "{err}"
            );
            std::fs::write(fx.path(CONFIG_FILE), "channel = \"dev\"\n").unwrap();
            assert_eq!(load(&fx.root).unwrap().unwrap().channel, "dev");
        }

        #[test]
        fn an_installed_build_refreshes_the_install_files_once() {
            let fx = Fixture::new("refresh-once");
            let state_dir = fx.state_dir();
            let Some(platform) = manifest::host_platform() else {
                return;
            };
            let release = state_dir
                .join("updates/7/staging")
                .join(manifest::stem(env!("CARGO_PKG_VERSION"), platform));
            std::fs::create_dir_all(&release).unwrap();
            let trial = State {
                installed: 7,
                previous: 3,
                ..State::default()
            };
            state::save(&state_dir, &trial).unwrap();
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let hook = || -> Refresh {
                let seen = std::sync::Arc::clone(&seen);
                Box::new(move |from: &Path| seen.lock().unwrap().push(from.to_path_buf()))
            };

            // A host `install` did not set up has no files to refresh.
            refresh_once(&state_dir, 7, hook());
            assert!(seen.lock().unwrap().is_empty());

            std::fs::write(state_dir.join(host::INSTALL_FILE), "").unwrap();
            // Not the build that was installed.
            refresh_once(&state_dir, 3, hook());
            assert!(seen.lock().unwrap().is_empty());

            refresh_once(&state_dir, 7, hook());
            refresh_once(&state_dir, 7, hook());
            assert_eq!(*seen.lock().unwrap(), vec![release]);
            assert_eq!(fx.state().refreshed, 7);
        }
    }
}

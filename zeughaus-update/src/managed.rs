//! The editor's own builds. An editor that follows a channel fetches a newer
//! build itself, checks it as the updater does (signature, archive,
//! `version`), and stages it here, with no more rights than its user's.
//!
//! On Linux and Windows the binary is copied to `<app_dir>/<build>/`
//! ([`stage`]), and every start of an older editor, wherever it was
//! installed, hands the start to it ([`handoff`]). The staged build is on
//! trial like an updater's, with its state in `<app_dir>/updates/state.json`:
//! each start handed to it counts while it is unconfirmed, it is confirmed
//! once it has run [`CONFIRM_AFTER`] ([`confirm_later`]), and the start after
//! [`STARTS`] counted ones refuses it, so the editor that was installed runs
//! again until a newer build is staged.
//!
//! On macOS the editor is an app bundle the user owns, replaced in place
//! ([`stage_app`]): no handoff and no trial.

use std::path::{Path, PathBuf};

use crate::CONFIRM_AFTER;
use crate::manifest::{self, Manifest};
use crate::state::{self, STARTS, State};

/// The editor's binary name without the platform's suffix, which its
/// `version` answers under.
const EDITOR: &str = "zeughaus";

/// The editor's binary, as the archive and a staged build hold it.
fn editor_file() -> String {
    format!("{EDITOR}{}", std::env::consts::EXE_SUFFIX)
}

/// Where the staged builds live: `<XDG_DATA_HOME or ~/.local/share>/zeughaus/app`
/// on Linux, `%LOCALAPPDATA%\zeughaus\app` on Windows; `None` on macOS,
/// whose editor replaces its bundle, and where the environment names no
/// home.
pub fn app_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    return std::env::var_os("LOCALAPPDATA")
        .map(|dir| PathBuf::from(dir).join("zeughaus").join("app"));
    #[cfg(target_os = "macos")]
    return None;
    #[cfg(not(any(windows, target_os = "macos")))]
    return crate::host::home_dir()
        .ok()
        .map(|home| crate::host::data_home(&home).join("zeughaus").join("app"));
}

/// The binary of the staged build `build`.
fn staged(app: &Path, build: u64) -> PathBuf {
    app.join(build.to_string()).join(editor_file())
}

/// What a start of the build `own` does about the staged build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Runs itself.
    Run,
    /// The staged build failed to come up [`STARTS`] times: it is refused,
    /// and this build runs.
    Refuse,
    /// Hands the start to the staged build, as one of its counted starts
    /// while it is unconfirmed.
    Exec { count_start: bool },
}

/// `exists`: whether the staged build's binary is there. A cargo build
/// (`own == 0`) never hands off.
fn decide(own: u64, state: &State, exists: bool) -> Decision {
    if own == 0 || state.installed <= own || state.refused == Some(state.installed) || !exists {
        Decision::Run
    } else if state.confirmed {
        Decision::Exec { count_start: false }
    } else if state.starts >= STARTS {
        Decision::Refuse
    } else {
        Decision::Exec { count_start: true }
    }
}

/// The staged build this start of `own` hands off to, `None` to run `own`.
pub fn handoff(own: u64) -> Option<PathBuf> {
    // A cargo build never hands off, so it reads nothing for it.
    if own == 0 {
        return None;
    }
    handoff_in(&app_dir()?, own)
}

fn handoff_in(app: &Path, own: u64) -> Option<PathBuf> {
    let state = match state::load(app) {
        Ok(state) => state?,
        Err(e) => {
            eprintln!("[update] {e}");
            return None;
        }
    };
    let installed = state.installed;
    let exe = staged(app, installed);
    match decide(own, &state, exe.is_file()) {
        Decision::Run => None,
        Decision::Refuse => {
            change(app, |state| {
                let now = state.installed == installed;
                if now {
                    state.refused = Some(installed);
                }
                now
            });
            eprintln!(
                "[update] build {installed} did not come up {STARTS} times; running build {own}"
            );
            None
        }
        Decision::Exec { count_start } => {
            if count_start {
                change(app, |state| {
                    let now = state.installed == installed;
                    if now {
                        state.starts += 1;
                    }
                    now
                });
            }
            Some(exe)
        }
    }
}

/// Edits the trial state under `app`; `edit` says whether it changed it. A
/// state that cannot be written is said and left.
fn change(app: &Path, edit: impl FnOnce(&mut State) -> bool) {
    if let Err(e) = state::modify(app, |state| (edit(state), ())) {
        eprintln!("[update] {e}");
    }
}

/// Confirms `own` once it has run [`CONFIRM_AFTER`], if it is the staged
/// build on trial: what an editor running a staged build starts.
pub fn confirm_later(own: u64) {
    let Some(app) = app_dir() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("zeughaus-confirm".into())
        .spawn(move || {
            std::thread::sleep(CONFIRM_AFTER);
            crate::confirm(&app, own);
        });
    if let Err(e) = spawned {
        eprintln!("[update] cannot start the confirmation: {e}");
    }
}

/// The staged build that was refused, which is not staged again.
pub fn refused() -> Option<u64> {
    state::load(&app_dir()?).ok().flatten()?.refused
}

/// The platform this editor runs on, as the release names it.
fn platform() -> Result<&'static str, String> {
    manifest::host_platform().ok_or_else(|| {
        format!(
            "no release is built for {} on {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })
}

/// Stages the editor of the release fetched into `dir`, whose manifest was
/// verified and whose archive for this platform was checked, as the build
/// every older start hands off to, on trial; `own` is the running build.
/// Answers the staged binary.
pub fn stage(dir: &Path, manifest: &Manifest, own: u64) -> Result<PathBuf, String> {
    let app = app_dir().ok_or("there is no directory for the editor's own builds")?;
    stage_in(&app, dir, manifest, platform()?, own)
}

fn stage_in(
    app: &Path,
    dir: &Path,
    manifest: &Manifest,
    platform: &str,
    own: u64,
) -> Result<PathBuf, String> {
    let build = manifest.build;
    let target = app.join(build.to_string());
    let exe = target.join(editor_file());
    // Another window of this user may have staged the build already, and on
    // Windows may run it: a binary in place is never removed.
    if !exe.is_file() {
        let artifact = manifest.artifact(platform)?;
        let top = crate::unpack(&dir.join(&artifact.file), dir, &manifest.version, platform)?;
        let binary = top.join(editor_file());
        crate::preflight(
            &binary,
            EDITOR,
            &format!("{} build {build}", manifest.version),
            dir,
        )?;
        // This process's own: another window may stage the same build now.
        let new = app.join(format!(".{build}.{}.new", std::process::id()));
        let _ = std::fs::remove_dir_all(&new);
        std::fs::create_dir_all(&new)
            .map_err(|e| format!("cannot create {}: {e}", new.display()))?;
        let copy = new.join(editor_file());
        std::fs::copy(&binary, &copy)
            .map_err(|e| format!("cannot write {}: {e}", copy.display()))?;
        // An empty one left by an attempt cut short; a binary in place is
        // another window's, staged meanwhile.
        if !exe.is_file() {
            let _ = std::fs::remove_dir_all(&target);
        }
        let placed = std::fs::rename(&new, &target);
        if placed.is_err() {
            let _ = std::fs::remove_dir_all(&new);
        }
        if let Err(e) = placed
            && !exe.is_file()
        {
            return Err(format!("cannot put {} in place: {e}", target.display()));
        }
    }
    state::modify(app, |state| {
        if state.installed == build {
            return (false, ());
        }
        state.installed = build;
        state.previous = own;
        state.starts = 0;
        state.confirmed = false;
        (true, ())
    })?;
    prune(app, &[build, own]);
    Ok(exe)
}

/// Removes every staged build but those of `keep`, and the staging copies
/// (`.<build>.<pid>.new`) a window that ended mid-copy left a day ago. One
/// that a running editor holds open on Windows stays until a later stage.
fn prune(app: &Path, keep: &[u64]) {
    let Ok(entries) = std::fs::read_dir(app) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        let build = name.parse::<u64>().ok();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let old_build = build.is_some_and(|build| !keep.contains(&build));
        let left_copy = name.starts_with('.') && name.ends_with(".new") && is_stale(&entry);
        if is_dir && (old_build || left_copy) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `entry` is a directory a day old: what a process that ended in
/// the middle of a fetch or a copy left, which no running one still writes.
pub fn is_stale(entry: &std::fs::DirEntry) -> bool {
    const STALE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
    entry.file_type().is_ok_and(|kind| kind.is_dir())
        && entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE)
}

/// macOS: replaces the app bundle that `exe` runs from with the one of the
/// release fetched into `dir` (verified and checked as for [`stage`]),
/// through renames beside it, and answers `exe`, which then names the new
/// build. An editor outside a bundle, or in one whose directory its user
/// cannot write, cannot replace itself.
#[cfg(unix)]
pub fn stage_app(dir: &Path, manifest: &Manifest, exe: &Path) -> Result<PathBuf, String> {
    let cannot = || format!("the editor at {} cannot replace itself", exe.display());
    let bundle = bundle_of(exe).ok_or_else(cannot)?;
    let parent = bundle
        .parent()
        .filter(|parent| writable(parent))
        .ok_or_else(cannot)?;
    let name = bundle
        .file_name()
        .ok_or_else(cannot)?
        .to_string_lossy()
        .into_owned();
    let platform = platform()?;
    let artifact = manifest.artifact(platform)?;
    let top = crate::unpack(&dir.join(&artifact.file), dir, &manifest.version, platform)?;
    let app = top.join("Zeughaus.app");
    crate::preflight(
        &app.join("Contents/MacOS").join(EDITOR),
        EDITOR,
        &format!("{} build {}", manifest.version, manifest.build),
        dir,
    )?;
    // A rename does not cross volumes: the bundle is copied beside the old
    // one first.
    let from = if same_volume(dir, parent) {
        app
    } else {
        let new = parent.join(format!(".{name}.new"));
        let _ = std::fs::remove_dir_all(&new);
        crate::replace::ditto(&app, &new)?;
        new
    };
    let old = parent.join(format!(".{name}.old"));
    let _ = std::fs::remove_dir_all(&old);
    if let Err(e) = std::fs::rename(bundle, &old) {
        let _ = std::fs::remove_dir_all(parent.join(format!(".{name}.new")));
        return Err(format!("cannot move {} aside: {e}", bundle.display()));
    }
    if let Err(e) = std::fs::rename(&from, bundle) {
        let _ = std::fs::rename(&old, bundle);
        let _ = std::fs::remove_dir_all(parent.join(format!(".{name}.new")));
        return Err(format!("cannot replace {}: {e}", bundle.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(exe.to_path_buf())
}

/// `<name>.app` when `exe` is `<name>.app/Contents/MacOS/<binary>`.
#[cfg(unix)]
fn bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    is_bundle.then_some(bundle)
}

/// Whether this process may create and rename entries in `dir`.
#[cfg(unix)]
fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(dir.as_os_str().as_bytes())
        // SAFETY: `access` reads the NUL-terminated path and nothing else.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

/// Whether `a` and `b` are on one file system, so a rename moves between
/// them.
#[cfg(unix)]
fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build 7 staged over build 3.
    fn staged_over_3(starts: u32) -> State {
        State {
            installed: 7,
            previous: 3,
            starts,
            ..State::default()
        }
    }

    #[test]
    fn a_cargo_build_never_hands_off() {
        assert_eq!(decide(0, &staged_over_3(0), true), Decision::Run);
    }

    #[test]
    fn an_unconfirmed_newer_build_takes_the_start_and_counts_it() {
        assert_eq!(
            decide(3, &staged_over_3(2), true),
            Decision::Exec { count_start: true }
        );
    }

    #[test]
    fn the_start_after_three_counted_ones_refuses_the_staged_build() {
        assert_eq!(decide(3, &staged_over_3(STARTS), true), Decision::Refuse);
    }

    #[test]
    fn a_refused_build_never_takes_the_start() {
        let refused = State {
            refused: Some(7),
            ..staged_over_3(STARTS)
        };
        assert_eq!(decide(3, &refused, true), Decision::Run);
    }

    #[test]
    fn a_confirmed_build_takes_every_start_without_counting() {
        let confirmed = State {
            confirmed: true,
            ..staged_over_3(STARTS)
        };
        assert_eq!(
            decide(3, &confirmed, true),
            Decision::Exec { count_start: false }
        );
    }

    #[test]
    fn a_staged_build_that_is_not_newer_or_not_there_is_left_alone() {
        // The installed editor caught up, or is the staged build itself.
        assert_eq!(decide(7, &staged_over_3(0), true), Decision::Run);
        assert_eq!(decide(9, &staged_over_3(0), true), Decision::Run);
        // Its directory was removed by hand.
        assert_eq!(decide(3, &staged_over_3(0), false), Decision::Run);
    }

    /// Tests that touch the filesystem and processes: the integration tier.
    /// The fixture's editor is a shell script, so unix only.
    #[cfg(unix)]
    mod io {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        use super::*;
        use crate::manifest::Artifact;

        const PLATFORM: &str = "linux-amd64";

        const VERSION: &str = "0.3.0-dev";

        /// A directory of its own under the temporary directory, removed
        /// when it goes.
        struct Scratch(PathBuf);

        impl Scratch {
            fn new(tag: &str) -> Scratch {
                let root = std::env::temp_dir().join(format!(
                    "zeughaus-update-managed-{tag}-{}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                Scratch(root)
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        /// The release of build `build` fetched into `dir`: an archive whose
        /// editor answers `version` as that build, and its manifest.
        fn fetched(dir: &Path, build: u64) -> Manifest {
            let stem = manifest::stem(VERSION, PLATFORM);
            let top = dir.join("pack").join(&stem);
            std::fs::create_dir_all(&top).unwrap();
            let editor = top.join(EDITOR);
            std::fs::write(
                &editor,
                format!("#!/bin/sh\n[ \"$1\" = version ] && echo '{VERSION} build {build}'\n"),
            )
            .unwrap();
            std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
            let archive = dir.join(manifest::archive_name(VERSION, PLATFORM));
            let packed = Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(dir.join("pack"))
                .arg(&stem)
                .status()
                .unwrap();
            assert!(packed.success());
            Manifest {
                format: manifest::FORMAT,
                channel: "dev".into(),
                build,
                version: VERSION.into(),
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                artifacts: vec![Artifact::of_file(PLATFORM, &archive).unwrap()],
            }
        }

        #[test]
        fn a_staged_build_lands_in_its_own_directory_and_takes_the_next_start() {
            let scratch = Scratch::new("stage");
            let app = scratch.0.join("app");
            let dir = scratch.0.join("fetched");
            std::fs::create_dir_all(&dir).unwrap();
            // An older staged build and the running one's.
            for build in ["3", "5"] {
                std::fs::create_dir_all(app.join(build)).unwrap();
            }
            let manifest = fetched(&dir, 7);

            let exe = stage_in(&app, &dir, &manifest, PLATFORM, 3).unwrap();
            assert_eq!(exe, app.join("7").join(EDITOR));
            let answer = Command::new(&exe).arg("version").output().unwrap();
            assert_eq!(
                String::from_utf8_lossy(&answer.stdout).trim(),
                "0.3.0-dev build 7"
            );
            let state = state::load(&app).unwrap().unwrap();
            assert_eq!(
                (
                    state.installed,
                    state.previous,
                    state.starts,
                    state.confirmed
                ),
                (7, 3, 0, false)
            );
            assert!(!app.join("5").exists());
            assert!(app.join("3").is_dir());
            assert!(!app.join(".7.new").exists());

            // The next start of build 3 hands off to it, counted.
            assert_eq!(handoff_in(&app, 3), Some(exe));
            assert_eq!(state::load(&app).unwrap().unwrap().starts, 1);
        }

        #[test]
        fn a_build_that_does_not_report_itself_is_not_staged() {
            let scratch = Scratch::new("preflight");
            let app = scratch.0.join("app");
            let dir = scratch.0.join("fetched");
            std::fs::create_dir_all(&dir).unwrap();
            let mut manifest = fetched(&dir, 6);
            manifest.build = 7;

            let err = stage_in(&app, &dir, &manifest, PLATFORM, 3).unwrap_err();
            assert!(err.contains("the new zeughaus does not start"), "{err}");
            assert!(!app.join("7").exists());
            assert_eq!(state::load(&app).unwrap(), None);
        }
    }
}

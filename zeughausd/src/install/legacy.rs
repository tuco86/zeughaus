//! The `zeughaus-runner` an install from before the daemon left behind: its
//! service, its files and its state directory. `install` retires it before
//! the daemon starts, so the old runner has let go of its port and its state
//! by then. No step makes the install fail: what does not work is said, and
//! the next step runs.
//!
//! The old runner's shims stay up: its units stopped the main process only
//! (`KillMode=process`), so open shells end with their programs.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Dirs, Profile, quiet};

/// The old runner's binary.
const RUNNER: &str = "zeughaus-runner";

/// Its systemd user unit.
const UNIT: &str = "zeughaus-runner.service";

/// Its launchd agent.
const LABEL: &str = "net.doodleshnookie.zeughaus-runner";

/// The state directory the old runner took without `--state-dir`.
const DEFAULT_STATE: &str = ".local/state/zeughaus";

/// What a worker's state directory kept for the old runner alone: its
/// listener's key and pinned URL, and its own updater's records.
const RUNNER_FILES: [&str; 4] = ["endpoint", "runner.pem", "update.toml", "install.toml"];

/// The VM script's path below a release's `share/` and an install's VM
/// directory.
const VM_SCRIPT: &str = "vm/win11/vm.sh";

/// The old desktop profile's icon, below the user's `~/.local/share`.
const USER_ICON: &str = "icons/hicolor/scalable/apps/net.doodleshnookie.Zeughaus.svg";

/// A user whose old runner is retired.
struct Account {
    name: String,
    uid: u32,
    gid: u32,
    home: PathBuf,
}

/// What the old install consists of.
struct Old {
    /// The unit or the launchd plist.
    service: PathBuf,
    /// The runner binary its service started.
    bin: Option<PathBuf>,
    /// The state directory it ran on.
    state: PathBuf,
}

/// Retires the old runner of every user the profile serves: `users` are the
/// system profile's mapped users. Answers the lines to print.
pub(super) fn retire(dirs: &Dirs, users: &[String]) -> Vec<String> {
    use crate::daemon::users::{by_name, current};

    let accounts: Vec<_> = match dirs.profile {
        Profile::System => users.iter().filter_map(|name| by_name(name)).collect(),
        Profile::Desktop | Profile::Macos => current().into_iter().collect(),
        Profile::Windows => Vec::new(),
    };
    let mut lines = Vec::new();
    for user in accounts {
        let account = Account {
            name: user.name,
            uid: user.uid,
            gid: user.gid,
            home: user.home,
        };
        // Where the new worker of this user keeps its state, resolved as the
        // daemon resolves it for the worker it starts.
        let new_state = match dirs.profile {
            Profile::System => zeughaus_link::credentials::state_dir_from(|key| {
                (key == "HOME").then(|| account.home.clone().into_os_string())
            }),
            _ => zeughaus_link::credentials::state_dir(),
        };
        retire_user(dirs, &account, &new_state, &mut lines);
    }
    lines
}

fn retire_user(dirs: &Dirs, account: &Account, new_state: &Path, lines: &mut Vec<String>) {
    let mut say =
        |what: String| lines.push(format!("[install] {RUNNER} of {}: {what}", account.name));
    // The files the root daemon creates for a user are theirs.
    let owner = (dirs.profile == Profile::System).then_some((account.uid, account.gid));
    if let Some(old) = find(dirs, account) {
        stop(dirs, account);
        remove(dirs, account, &old, &mut say);
        move_state(&old.state, new_state, owner, &mut say);
    }
    let vm_script = (dirs.profile == Profile::System).then(|| dirs.vm(VM_SCRIPT));
    clean(new_state, owner, vm_script.as_deref(), &mut say);
}

/// The old install of `account`, if there is one.
fn find(dirs: &Dirs, account: &Account) -> Option<Old> {
    let default_state = account.home.join(DEFAULT_STATE);
    if dirs.profile == Profile::Macos {
        let plist = launch_agent(account);
        return plist.exists().then(|| Old {
            service: plist,
            bin: Some(dirs.bin.join(RUNNER)),
            state: default_state,
        });
    }
    let unit = user_unit(account);
    let dropins = dropins_of(&unit);
    if !unit.exists() && !dropins.exists() {
        return None;
    }
    let text = std::fs::read_to_string(&unit).unwrap_or_default();
    let mut confs: Vec<PathBuf> = std::fs::read_dir(&dropins)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "conf"))
        .collect();
    confs.sort();
    let confs: Vec<String> = confs
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();
    let confs: Vec<&str> = confs.iter().map(String::as_str).collect();
    let (bin, state) = match exec_start(&text, &confs, &account.home) {
        Some((bin, state)) => (Some(bin), state),
        None => (None, default_state),
    };
    Some(Old {
        service: unit,
        bin,
        state,
    })
}

fn user_unit(account: &Account) -> PathBuf {
    account.home.join(".config/systemd/user").join(UNIT)
}

fn dropins_of(unit: &Path) -> PathBuf {
    unit.with_file_name(format!("{UNIT}.d"))
}

fn launch_agent(account: &Account) -> PathBuf {
    account
        .home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

/// The binary and the state directory of the effective `ExecStart` of a unit
/// and its drop-ins, in the order systemd reads them: the last non-empty
/// line wins, an empty one resets.
fn exec_start(unit: &str, dropins: &[&str], home: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut line = None;
    for text in std::iter::once(unit).chain(dropins.iter().copied()) {
        for row in text.lines() {
            if let Some(value) = row.trim().strip_prefix("ExecStart=") {
                let value = value.trim();
                line = (!value.is_empty()).then_some(value);
            }
        }
    }
    let home_text = home.to_string_lossy();
    let words: Vec<String> = line?
        .split_whitespace()
        .map(|word| word.replace("%h", &home_text))
        .collect();
    let bin = PathBuf::from(words.first()?);
    let state = words
        .iter()
        .position(|word| word == "--state-dir")
        .and_then(|at| words.get(at + 1))
        .map_or_else(|| home.join(DEFAULT_STATE), PathBuf::from);
    Some((bin, state))
}

/// Stops and disables the old service. Its failure is said by `quiet`.
fn stop(dirs: &Dirs, account: &Account) {
    let mut command = match dirs.profile {
        Profile::System => user_systemctl(account, &["disable", "--now", UNIT]),
        Profile::Desktop => {
            let mut command = Command::new("systemctl");
            command.args(["--user", "disable", "--now", UNIT]);
            command
        }
        Profile::Macos => {
            let mut command = Command::new("launchctl");
            command
                .arg("bootout")
                .arg(format!("gui/{}/{LABEL}", account.uid));
            command
        }
        Profile::Windows => return,
    };
    quiet(
        &mut command,
        &format!("{RUNNER} of {}: cannot stop it", account.name),
    );
}

/// `systemctl` against the systemd manager of `account`, from root.
fn user_systemctl(account: &Account, args: &[&str]) -> Command {
    let mut command = Command::new("systemctl");
    command
        .args(["--user", "-M"])
        .arg(format!("{}@", account.name))
        .args(args);
    command
}

/// Removes the old service's files and binaries.
fn remove(dirs: &Dirs, account: &Account, old: &Old, say: &mut impl FnMut(String)) {
    let mut files = vec![old.service.clone()];
    if dirs.profile == Profile::Macos {
        files.push(account.home.join("Library/Logs/zeughaus-runner.log"));
    }
    if let Some(bin) = old.bin.as_ref().filter(|bin| bin.ends_with(RUNNER)) {
        files.push(bin.clone());
        files.push(bin.with_file_name(format!("{RUNNER}.previous")));
        if dirs.profile == Profile::System {
            // The old desktop profile's editor and menu entry shadow the
            // system profile's in PATH and in the menu.
            files.push(bin.with_file_name("zeughaus"));
            files.push(bin.with_file_name("zeughaus.previous"));
            let data = account.home.join(".local/share");
            files.push(data.join("applications/net.doodleshnookie.Zeughaus.desktop"));
            files.push(data.join(USER_ICON));
        }
    }
    let mut removed = Vec::new();
    let mut removed_icon = false;
    for file in files {
        match std::fs::remove_file(&file) {
            Ok(()) => {
                removed_icon |= file.ends_with(USER_ICON);
                removed.push(file.display().to_string());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => say(format!("cannot remove {}: {e}", file.display())),
        }
    }
    if removed_icon {
        // The user's icon cache still names the removed icon and stays valid,
        // since only a subdirectory changed: GTK and GNOME Shell then show no
        // icon instead of looking on in /usr/local/share. Root rebuilds it, so
        // it goes back to the user.
        let data = account.home.join(".local/share");
        super::refresh_icon_cache(&data);
        let cache = data.join("icons/hicolor/icon-theme.cache");
        if cache.is_file()
            && let Err(e) = std::os::unix::fs::chown(&cache, Some(account.uid), Some(account.gid))
        {
            say(format!("cannot hand {} back: {e}", cache.display()));
        }
    }
    if dirs.profile != Profile::Macos {
        let dropins = dropins_of(&old.service);
        match std::fs::remove_dir_all(&dropins) {
            Ok(()) => removed.push(dropins.display().to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => say(format!("cannot remove {}: {e}", dropins.display())),
        }
        let mut reload = match dirs.profile {
            Profile::System => user_systemctl(account, &["daemon-reload"]),
            _ => {
                let mut command = Command::new("systemctl");
                command.args(["--user", "daemon-reload"]);
                command
            }
        };
        quiet(
            &mut reload,
            &format!("{RUNNER} of {}: cannot reload its systemd", account.name),
        );
    }
    if !removed.is_empty() {
        say(format!("removed {}", removed.join(", ")));
    }
}

/// Moves the old state directory to the new one, or merges it in by
/// renames when the new one exists already. `owner` gets every directory
/// created on the way; a rename keeps the owner.
fn move_state(old: &Path, new: &Path, owner: Option<(u32, u32)>, say: &mut impl FnMut(String)) {
    if old == new || !old.exists() {
        return;
    }
    if new.starts_with(old) || old.starts_with(new) {
        say(format!(
            "cannot move {} to {}: one holds the other",
            old.display(),
            new.display()
        ));
        return;
    }
    if new.symlink_metadata().is_err() {
        if let Some(parent) = new.parent()
            && let Err(e) = create_owned(parent, owner)
        {
            say(format!("cannot create {}: {e}", parent.display()));
            return;
        }
        match std::fs::rename(old, new) {
            Ok(()) => say(format!("moved {} to {}", old.display(), new.display())),
            Err(e) => say(format!(
                "cannot move {} to {}: {e}",
                old.display(),
                new.display()
            )),
        }
        return;
    }
    let mut left = Vec::new();
    merge(old, new, Path::new(""), &mut left, say);
    remove_empty(old);
    say(format!("merged {} into {}", old.display(), new.display()));
    if !left.is_empty() {
        say(format!("left in {}: {}", old.display(), left.join(", ")));
    }
}

/// Creates `dir` and its missing parents, each owned by `owner`.
fn create_owned(dir: &Path, owner: Option<(u32, u32)>) -> std::io::Result<()> {
    let missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|ancestor| ancestor.symlink_metadata().is_err())
        .collect();
    std::fs::create_dir_all(dir)?;
    if let Some((uid, gid)) = owner {
        for created in missing {
            std::os::unix::fs::chown(created, Some(uid), Some(gid))?;
        }
    }
    Ok(())
}

/// Renames every entry of `from` that `to` lacks into `to`, one level down
/// where both hold a real directory of that name. What both hold otherwise
/// stays in `from`, named in `left` by its path below the top.
fn merge(
    from: &Path,
    to: &Path,
    below: &Path,
    left: &mut Vec<String>,
    say: &mut impl FnMut(String),
) {
    let entries = match std::fs::read_dir(from) {
        Ok(entries) => entries,
        Err(e) => {
            say(format!("cannot read {}: {e}", from.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let source = entry.path();
        let target = to.join(&name);
        match target.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if let Err(e) = std::fs::rename(&source, &target) {
                    say(format!(
                        "cannot move {} to {}: {e}",
                        source.display(),
                        target.display()
                    ));
                }
            }
            Ok(meta) => {
                let both_dirs = meta.is_dir() && entry.file_type().is_ok_and(|kind| kind.is_dir());
                let below = below.join(&name);
                if both_dirs {
                    merge(&source, &target, &below, left, say);
                } else {
                    left.push(below.display().to_string());
                }
            }
            Err(e) => say(format!("cannot read {}: {e}", target.display())),
        }
    }
}

/// Removes the directories left empty in `dir`, bottom-up, `dir` included.
fn remove_empty(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty(&entry.path());
        }
    }
    // Fails while anything is left, which is the point.
    let _ = std::fs::remove_dir(dir);
}

/// Drops what the worker's state directory kept for the old runner alone,
/// and rewrites its `enlist.toml` for the worker. A CI's state directory is
/// left alone.
fn clean(
    state: &Path,
    owner: Option<(u32, u32)>,
    vm_script: Option<&Path>,
    say: &mut impl FnMut(String),
) {
    if !state.is_dir() || state.join("ci.toml").exists() {
        return;
    }
    let mut removed = Vec::new();
    for name in RUNNER_FILES {
        match std::fs::remove_file(state.join(name)) {
            Ok(()) => removed.push(name),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => say(format!("cannot remove {}: {e}", state.join(name).display())),
        }
    }
    let updates = state.join("updates");
    match std::fs::remove_dir_all(&updates) {
        Ok(()) => removed.push("updates/"),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => say(format!("cannot remove {}: {e}", updates.display())),
    }
    if !removed.is_empty() {
        say(format!(
            "removed {} from {}",
            removed.join(", "),
            state.display()
        ));
    }

    let path = state.join("enlist.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return,
        Err(e) => {
            say(format!("cannot read {}: {e}", path.display()));
            return;
        }
    };
    let Some((text, changes)) = rewrite_enlist(&text, vm_script) else {
        return;
    };
    match write_like(&path, &text, owner) {
        Ok(()) => say(format!("enlist.toml: {changes}")),
        Err(e) => say(format!("cannot rewrite {}: {e}", path.display())),
    }
}

/// Replaces `path` with `text` through a temporary file, keeping its mode,
/// owned by `owner`.
fn write_like(path: &Path, text: &str, owner: Option<(u32, u32)>) -> std::io::Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::set_permissions(&tmp, std::fs::metadata(path)?.permissions())?;
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::chown(&tmp, Some(uid), Some(gid))?;
    }
    std::fs::rename(&tmp, path)
}

/// An old runner's `enlist.toml` as the worker reads it: without the
/// runner's own `name` and `addresses`, and with the Windows VM's script
/// at `vm_script`, where the system profile installs it. Answers the new
/// text and what changed, or `None` when nothing has to.
fn rewrite_enlist(text: &str, vm_script: Option<&Path>) -> Option<(String, String)> {
    let mut doc: toml_edit::DocumentMut = text.parse().ok()?;
    let mut changes = Vec::new();
    let dropped: Vec<&str> = ["name", "addresses"]
        .into_iter()
        .filter(|key| doc.remove(key).is_some())
        .collect();
    if !dropped.is_empty() {
        changes.push(format!("dropped {}", dropped.join(", ")));
    }
    if let Some(script) = vm_script.and_then(Path::to_str)
        && let Some(machines) = doc
            .get_mut("machines")
            .and_then(toml_edit::Item::as_table_like_mut)
    {
        for (name, machine) in machines.iter_mut() {
            let Some(machine) = machine.as_table_like_mut() else {
                continue;
            };
            if machine.get("kind").and_then(toml_edit::Item::as_str) != Some("windows-vm") {
                continue;
            }
            let Some(value) = machine
                .get_mut("script")
                .and_then(toml_edit::Item::as_value_mut)
            else {
                continue;
            };
            let Some(old) = value.as_str() else {
                continue;
            };
            if !old.ends_with(&format!("/{VM_SCRIPT}")) || old == script {
                continue;
            }
            let decor = value.decor().clone();
            *value = toml_edit::Value::from(script);
            *value.decor_mut() = decor;
            changes.push(format!("machines.{}.script -> {script}", name.get()));
        }
    }
    (!changes.is_empty()).then(|| (doc.to_string(), changes.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `deploy/runner/enlist.toml.example` of the old runner.
    const OLD_ENLIST: &str = r#"# <state-dir>/enlist.toml: enlists this runner into a zeughaus-ci service.
# Without the file the runner serves its own graphs and terminals and dials
# nobody. The CI must list this runner's fingerprint (the one in its endpoint
# file) under [runners.<name>] in its ci.toml.

# The CI's pinned URL: the line `zeughaus-ci serve` printed (its `endpoint` file).
ci = "weida://sha256:<fp>@10.8.0.1:7444/"
# The name this runner enlists under; [a-z0-9][a-z0-9-]*.
name = "tuco-pc"
# CI_CPUS of host jobs; the machine's parallelism by default.
cpus = 16
# Size limit of the host workspaces under <state-dir>/ci/work.
budget_gb = 50
# Size limit of the blob cache under <state-dir>/ci/blobs: the files of the
# artifact sets this runner fetched, kept so a file is fetched once.
blob_cache_gb = 8
# The ip:port pairs this runner's listener answers at, best first (at most
# 8). The CI announces them under the runner's name, and editors dial the
# runner there. By default the address of its endpoint URL, when that is an
# IP another machine can reach.
addresses = ["10.8.0.10:7444"]

# Present: this runner runs `image = ...` jobs in rootless podman containers.
# [containers] and [machines] need a unix host; a Windows runner refuses them.
[containers]
cpus = 12
memory = "24g"

# A machine behind this runner, named in a job's `machine` key (and in the
# CI's `runners.<name>.machines`).
[machines.win11]
kind = "windows-vm"
script = "/var/lib/zeughaus/lib/vm/win11/vm.sh"
dir = "/var/lib/zeughaus/vm/win11"
ssh_host = "win11-ci"
cpus = 8
memory = "12G"
cache_disk = "100G"
idle_minutes = 20
"#;

    #[test]
    fn the_old_service_unit_names_its_binary_and_state_directory() {
        let home = Path::new("/var/lib/zeughaus");
        let unit = "[Service]\nType=simple\n\
                    ExecStart=/var/lib/zeughaus/bin/zeughaus-runner --state-dir %h/state \
                    --keep-runs 20 --feed-addr 10.8.0.10:7444\n\
                    ExecReload=/bin/kill -USR1 $MAINPID\n";
        assert_eq!(
            exec_start(unit, &[], home),
            Some((
                PathBuf::from("/var/lib/zeughaus/bin/zeughaus-runner"),
                PathBuf::from("/var/lib/zeughaus/state"),
            ))
        );
    }

    #[test]
    fn a_drop_in_replaces_the_desktop_units_command_line() {
        let home = Path::new("/home/u");
        let unit = "[Service]\nExecStart=/home/u/.cargo/bin/zeughaus-runner\n";
        let feed_addr = "[Service]\nExecStart=\n\
                         ExecStart=%h/.cargo/bin/zeughaus-runner --feed-addr 10.8.0.10:7443\n";
        assert_eq!(
            exec_start(unit, &[feed_addr], home),
            Some((
                PathBuf::from("/home/u/.cargo/bin/zeughaus-runner"),
                PathBuf::from("/home/u/.local/state/zeughaus"),
            ))
        );
        // An empty line alone leaves nothing to start.
        assert_eq!(exec_start(unit, &["[Service]\nExecStart=\n"], home), None);
    }

    #[test]
    fn an_old_enlist_file_loses_the_runners_keys_and_gets_the_installed_vm_script() {
        let script = Path::new("/usr/local/lib/zeughausd/vm/win11/vm.sh");
        let (text, changes) = rewrite_enlist(OLD_ENLIST, Some(script)).unwrap();
        assert_eq!(
            changes,
            "dropped name, addresses; machines.win11.script -> \
             /usr/local/lib/zeughausd/vm/win11/vm.sh"
        );
        assert!(!text.contains("name = "), "{text}");
        assert!(!text.contains("addresses"), "{text}");
        assert!(
            text.contains("script = \"/usr/local/lib/zeughausd/vm/win11/vm.sh\"\n"),
            "{text}"
        );
        // Every other line, comments included, is kept as it was.
        assert!(
            text.starts_with("# <state-dir>/enlist.toml: enlists"),
            "{text}"
        );
        assert!(text.contains("# The CI's pinned URL"), "{text}");
        assert!(text.contains("cpus = 16\n"), "{text}");
        assert!(text.contains("# A machine behind this runner"), "{text}");
        assert!(
            text.contains("dir = \"/var/lib/zeughaus/vm/win11\"\n"),
            "{text}"
        );

        // The rewritten file is one the worker's file already is.
        assert_eq!(rewrite_enlist(&text, Some(script)), None);
        // Without the system profile's VM directory the script stays.
        let (desktop, _) = rewrite_enlist(OLD_ENLIST, None).unwrap();
        assert!(desktop.contains("/var/lib/zeughaus/lib/vm/win11/vm.sh"));
    }

    /// Tests that write files: the integration tier.
    mod io {
        use super::super::super::Env;
        use super::*;

        #[test]
        fn retiring_moves_the_old_state_into_the_new_and_keeps_what_both_hold() {
            let root = std::env::temp_dir().join(format!("zeughaus-legacy-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join("home");
            let write = |path: &Path, text: &str| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            };
            let unit = home.join(".config/systemd/user").join(UNIT);
            write(
                &unit,
                &format!(
                    "[Service]\nExecStart={}/bin/zeughaus-runner --state-dir %h/state\n",
                    home.display()
                ),
            );
            write(&home.join("bin/zeughaus-runner"), "old runner");
            let old_state = home.join("state");
            write(&old_state.join("graphs/a.zgh"), "graph");
            write(&old_state.join("enlist.toml"), "name = \"old\"\n");
            write(&old_state.join("runner.pem"), "key");
            let new_state = home.join(".local/state/zeughaus");
            write(&new_state.join("enlist.toml"), "cpus = 4\n");

            let env = Env {
                root: root.join("sys"),
                config: home.join(".config"),
                data: home.join(".local/share"),
                cargo_home: None,
                program_data: root.join("ProgramData"),
                program_files: root.join("Program Files"),
                home: home.clone(),
            };
            let bin = root.join("sys/usr/local/bin");
            let dirs = Dirs {
                profile: Profile::System,
                env: &env,
                bin: &bin,
                state: &root.join("sys/var/lib/zeughausd"),
            };
            // No such user: the systemctl calls against its manager fail and
            // are only said.
            // SAFETY: getuid and getgid cannot fail.
            let account = Account {
                name: format!("zeughaus-legacy-{}", std::process::id()),
                uid: unsafe { libc::getuid() },
                gid: unsafe { libc::getgid() },
                home: home.clone(),
            };
            let mut lines = Vec::new();
            retire_user(&dirs, &account, &new_state, &mut lines);
            let text = lines.join("\n");

            assert_eq!(
                std::fs::read_to_string(new_state.join("graphs/a.zgh")).unwrap(),
                "graph"
            );
            // The new worker's file wins; the old one stays and is named.
            assert_eq!(
                std::fs::read_to_string(new_state.join("enlist.toml")).unwrap(),
                "cpus = 4\n"
            );
            assert!(old_state.join("enlist.toml").exists());
            assert!(
                text.contains(&format!("left in {}: enlist.toml", old_state.display())),
                "{text}"
            );
            // The old runner's key moved in and was dropped there.
            assert!(!new_state.join("runner.pem").exists(), "{text}");
            assert!(!old_state.join("graphs").exists(), "{text}");
            assert!(!unit.exists(), "{text}");
            assert!(!home.join("bin/zeughaus-runner").exists(), "{text}");

            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

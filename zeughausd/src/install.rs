//! `install <profile>`: puts an unpacked release on this host as one of the
//! ways `zeughausd serve` is run, and leaves `install.toml` and `update.toml`
//! in the daemon's state directory so the daemon follows the release channel
//! from then on.
//!
//! ```text
//! zeughausd [--state-dir D] install <system|desktop|macos|windows>
//!     [--channel C] [--bin-dir B] [--from DIR] [--service NAME] [--no-service]
//! ```
//!
//! - `system` (Linux, as root): the daemon of every user `zeughausd.toml`
//!   maps. Binaries in `/usr/local/bin`, the system unit
//!   `/etc/systemd/system/zeughausd.service`, the menu entry and icon under
//!   `/usr/local/share`, the scripts of the Windows VM a CI user's worker
//!   boots under `/usr/local/lib/zeughausd/vm/win11/` (the `script` of an
//!   `enlist.toml` machine) and the ssh config of that VM's guest in
//!   `/etc/ssh/ssh_config.d/zeughaus-win11.conf`; linger for every mapped
//!   user, whose worker runs in that user's systemd manager.
//! - `desktop` (Linux): one user's own daemon as a systemd user unit,
//!   binaries in `~/.cargo/bin`, the menu entry and icon.
//! - `macos`: one user's daemon as a launchd agent, `Zeughaus.app`.
//! - `windows` (as an administrator): the service of every user
//!   `zeughausd.toml` maps, `zeughausd serve --service <name>` as
//!   LocalSystem (`zeughausd` unless `--service` names another, for a second
//!   one beside it). Binaries in `C:\Program Files\zeughaus`, which only
//!   LocalSystem and the administrators may write, since the service runs
//!   them; its state in `%ProgramData%\<name>`, and `maintain.toml` in
//!   `share\` there, which every served user's worker reads. The service is
//!   registered or updated (automatic start, started again 5 s after it
//!   stopped for a restart or failed) and started or restarted.
//!
//! Every profile puts `zeughausd` and `zeughaus-cli` side by side: the
//! daemon's workers start the client from there, and the updater replaces
//! both together.
//!
//! A profile is three kinds of steps: the binaries, copied from the release
//! by a rename; the files of the release's `share/`, written where the
//! profile wants them with `@BINDIR@`, `@HOME@` and `@LOGS@` filled in; and
//! the service, started or reloaded. Every build the updater installs
//! writes the files again from its own release ([`refresh`]); binaries and
//! service are the updater's own business then.

use std::path::{Path, PathBuf};
use std::process::Command;

use zeughaus_update::Product;
use zeughaus_update::host::{self, FileStep, InstallConfig};

const USAGE: &str = "usage: zeughausd [--state-dir D] install \
<system|desktop|macos|windows> [--channel C] [--bin-dir B] [--from DIR] [--service NAME] [--no-service]";

/// The systemd unit of the system and the desktop profile.
const UNIT: &str = "zeughausd.service";

/// The launchd agent of the macos profile.
const LABEL: &str = "net.doodleshnookie.zeughausd";

/// The command line client, installed beside the daemon.
const CLI: &str = "zeughaus-cli";

/// The editor's binary.
const EDITOR: &str = "zeughaus";

/// The configuration `zeughausd serve` reads from its state directory when
/// no `--config` is given, as the system unit starts it.
const CONFIG: &str = "zeughausd.toml";

/// The scripts of the Windows VM a CI user's worker boots, and their modes.
const VM_FILES: [(&str, u32); 6] = [
    ("vm/win11/vm.sh", 0o755),
    ("vm/win11/autounattend.xml", 0o644),
    ("vm/win11/setup.ps1", 0o644),
    ("vm/win11/firstboot.ps1", 0o644),
    ("vm/win11/toolchain.ps1", 0o644),
    ("vm/win11/prepare.ps1", 0o644),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    /// The root daemon of a Linux host, for every mapped user.
    System,
    /// A Linux user's own daemon and editor: systemd user unit, desktop
    /// entry.
    Desktop,
    /// A macOS user's daemon and `Zeughaus.app`: launchd agent.
    Macos,
    /// The Windows service of every mapped user.
    Windows,
}

impl Profile {
    fn parse(name: &str) -> Option<Profile> {
        match name {
            "system" => Some(Profile::System),
            "desktop" => Some(Profile::Desktop),
            "macos" => Some(Profile::Macos),
            "windows" => Some(Profile::Windows),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Profile::System => "system",
            Profile::Desktop => "desktop",
            Profile::Macos => "macos",
            Profile::Windows => "windows",
        }
    }

    /// Whether this host is one the profile is for.
    fn fits_host(self) -> bool {
        match self {
            Profile::System | Profile::Desktop => cfg!(target_os = "linux"),
            Profile::Macos => cfg!(target_os = "macos"),
            Profile::Windows => cfg!(windows),
        }
    }
}

/// The directories the environment names, read once so a test can give its
/// own.
struct Env {
    /// `/`: the system profile writes under it.
    root: PathBuf,
    home: PathBuf,
    /// `$XDG_CONFIG_HOME` or `~/.config`.
    config: PathBuf,
    /// `$XDG_DATA_HOME` or `~/.local/share`.
    data: PathBuf,
    /// `$CARGO_HOME`, where the desktop and macos binaries go by default.
    cargo_home: Option<PathBuf>,
    /// `%ProgramData%`, where the Windows service keeps its state.
    program_data: PathBuf,
    /// `%ProgramFiles%`, where its binaries go by default.
    program_files: PathBuf,
}

impl Env {
    fn from_process() -> Result<Env, String> {
        let home = host::home_dir()?;
        let windows = |var: &str, default: &str| {
            std::env::var_os(var)
                .filter(|dir| !dir.is_empty())
                .map_or_else(|| PathBuf::from(default), PathBuf::from)
        };
        Ok(Env {
            root: PathBuf::from("/"),
            config: host::config_home(&home),
            data: host::data_home(&home),
            cargo_home: std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute()),
            program_data: windows("ProgramData", r"C:\ProgramData"),
            program_files: windows("ProgramFiles", r"C:\Program Files"),
            home,
        })
    }
}

/// Where a profile's files go.
struct Dirs<'a> {
    profile: Profile,
    env: &'a Env,
    bin: &'a Path,
    /// The daemon's state directory.
    state: &'a Path,
}

impl Dirs<'_> {
    /// The systemd unit, for the profiles that have one.
    fn unit(&self) -> Option<PathBuf> {
        match self.profile {
            Profile::System => Some(self.env.root.join("etc/systemd/system").join(UNIT)),
            Profile::Desktop => Some(self.env.config.join("systemd/user").join(UNIT)),
            Profile::Macos | Profile::Windows => None,
        }
    }

    fn plist(&self) -> PathBuf {
        self.env
            .home
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"))
    }

    fn logs(&self) -> PathBuf {
        self.env.home.join("Library/Logs")
    }

    /// Where the menu entry and its icon go: the user's own data directory,
    /// or the one every user's menu reads.
    fn data(&self) -> PathBuf {
        match self.profile {
            Profile::System => self.env.root.join("usr/local/share"),
            _ => self.env.data.clone(),
        }
    }

    fn desktop_entry(&self) -> PathBuf {
        self.data()
            .join("applications/net.doodleshnookie.Zeughaus.desktop")
    }

    fn icon(&self) -> PathBuf {
        self.data()
            .join("icons/hicolor/scalable/apps/net.doodleshnookie.Zeughaus.svg")
    }

    fn app(&self) -> PathBuf {
        self.env.home.join("Applications/Zeughaus.app")
    }

    /// A file of the VM's scripts, at its path in the repository. Root owns
    /// them and every user reads them: the worker that boots the VM runs as
    /// its CI user, and the files are rewritten by the root daemon's
    /// updater.
    fn vm(&self, share: &str) -> PathBuf {
        self.env.root.join("usr/local/lib/zeughausd").join(share)
    }

    /// The ssh config of the VM's guest, for every user: the worker reaches
    /// it as `win11-ci` without a config of its own that this would
    /// overwrite.
    fn ssh_config(&self) -> PathBuf {
        self.env
            .root
            .join("etc/ssh/ssh_config.d/zeughaus-win11.conf")
    }

    /// What every served user's worker reads, in the Windows service's
    /// state directory.
    fn share(&self) -> PathBuf {
        self.state.join("share")
    }
}

/// The files of the release's `share/` a profile writes, and where.
fn file_steps(dirs: &Dirs) -> Vec<FileStep> {
    let step = |share, to, mode| FileStep { share, to, mode };
    let menu = || {
        [
            step(
                "deploy/net.doodleshnookie.Zeughaus.desktop",
                dirs.desktop_entry(),
                0o644,
            ),
            step("zeughaus/assets/icon/zeughaus.svg", dirs.icon(), 0o644),
        ]
    };
    match dirs.profile {
        Profile::System => {
            let mut steps = vec![step(
                "deploy/zeughausd.service",
                dirs.unit().expect("the system profile has a unit"),
                0o644,
            )];
            steps.extend(menu());
            steps.extend(
                VM_FILES
                    .iter()
                    .map(|&(share, mode)| step(share, dirs.vm(share), mode)),
            );
            steps.push(step("deploy/runner/ssh_config", dirs.ssh_config(), 0o644));
            steps
        }
        Profile::Desktop => {
            let mut steps = vec![step(
                "deploy/desktop/zeughausd.service",
                dirs.unit().expect("the desktop profile has a unit"),
                0o644,
            )];
            steps.extend(menu());
            steps
        }
        Profile::Macos => vec![step(
            "deploy/macos/net.doodleshnookie.zeughausd.plist",
            dirs.plist(),
            0o644,
        )],
        Profile::Windows => vec![step(
            "deploy/windows/maintain.toml",
            dirs.share().join("maintain.toml"),
            0o644,
        )],
    }
}

/// What the placeholders in a profile's files stand for.
fn values(dirs: &Dirs) -> [(&'static str, String); 3] {
    [
        ("@BINDIR@", dirs.bin.display().to_string()),
        ("@HOME@", dirs.env.home.display().to_string()),
        ("@LOGS@", dirs.logs().display().to_string()),
    ]
}

/// Reads and renders a profile's files without writing them.
fn render(dirs: &Dirs, from: &Path) -> Result<Vec<host::Rendered>, String> {
    let values = values(dirs);
    let pairs: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
    host::render_files(from, &file_steps(dirs), &pairs)
}

/// The binaries of a profile: from the release at `from`, to where they go.
fn binaries(dirs: &Dirs, from: &Path) -> Vec<(PathBuf, PathBuf)> {
    let suffix = std::env::consts::EXE_SUFFIX;
    let mut binaries: Vec<(PathBuf, PathBuf)> = [Product::Daemon.binary(), CLI]
        .into_iter()
        .map(|name| {
            let file = format!("{name}{suffix}");
            (from.join(&file), dirs.bin.join(file))
        })
        .collect();
    binaries.push(match dirs.profile {
        Profile::Macos => (from.join("Zeughaus.app"), dirs.app()),
        Profile::System | Profile::Desktop | Profile::Windows => {
            let file = format!("{EDITOR}{suffix}");
            (from.join(&file), dirs.bin.join(file))
        }
    });
    binaries
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    profile: Profile,
    channel: String,
    bin_dir: Option<PathBuf>,
    from: Option<PathBuf>,
    /// The Windows service's name.
    service: String,
    /// Leaves the service alone: for a caller that controls it itself.
    no_service: bool,
}

fn parse(args: &[String]) -> Result<Request, String> {
    let (name, rest) = args.split_first().ok_or_else(|| USAGE.to_owned())?;
    let profile = Profile::parse(name).ok_or_else(|| format!("no profile {name:?}\n{USAGE}"))?;
    let mut request = Request {
        profile,
        channel: "dev".to_owned(),
        bin_dir: None,
        from: None,
        service: zeughaus_route::client::SERVICE.to_owned(),
        no_service: false,
    };
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        if flag == "--no-service" {
            request.no_service = true;
            continue;
        }
        let value = rest
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--channel" => request.channel = value.clone(),
            "--bin-dir" => request.bin_dir = Some(PathBuf::from(value)),
            "--from" => request.from = Some(PathBuf::from(value)),
            "--service" => request.service = value.clone(),
            _ => return Err(format!("unknown flag {flag}\n{USAGE}")),
        }
    }
    Ok(request)
}

/// `install`, from the command line: answers the line to print.
/// `state_dir` is the daemon's when `--state-dir` named it.
pub fn run(args: &[String], state_dir: Option<&Path>) -> Result<String, String> {
    let request = parse(args)?;
    if !request.profile.fits_host() {
        return Err(format!(
            "the {} profile is not for {}",
            request.profile.name(),
            std::env::consts::OS
        ));
    }
    // A daemon started as root serves every mapped user from the system
    // manager; one started as a user serves that user alone.
    let root = crate::daemon::users::is_root();
    match request.profile {
        Profile::System if !root => return Err("install system runs as root".into()),
        Profile::Desktop if root => {
            return Err(
                "install desktop runs as the user it is for; as root, install system".into(),
            );
        }
        _ => {}
    }
    let from = match request.from.clone() {
        Some(from) => from,
        None => std::env::current_exe()
            .map_err(|e| format!("this executable cannot be located: {e}"))?
            .parent()
            .map(Path::to_path_buf)
            .ok_or("this executable has no directory")?,
    };
    let env = Env::from_process()?;
    let state_dir = state_dir.map_or_else(|| default_state_dir(&request, &env), Path::to_path_buf);
    install(&request, &state_dir, &from, &env)
}

/// The daemon's state directory a profile records itself in: the root
/// daemon's, the Windows service's under `%ProgramData%`, or the one of this
/// user's daemon.
fn default_state_dir(request: &Request, env: &Env) -> PathBuf {
    match request.profile {
        Profile::System => zeughaus_route::client::system_state_dir(),
        Profile::Desktop | Profile::Macos => {
            zeughaus_link::credentials::state_dir().join("zeughausd")
        }
        Profile::Windows => env.program_data.join(&request.service),
    }
}

/// Where a profile puts its binaries unless `--bin-dir` says.
fn bin_dir(request: &Request, env: &Env) -> PathBuf {
    if let Some(bin) = &request.bin_dir {
        return bin.clone();
    }
    match request.profile {
        Profile::System => env.root.join("usr/local/bin"),
        Profile::Desktop | Profile::Macos => env
            .cargo_home
            .clone()
            .unwrap_or_else(|| env.home.join(".cargo"))
            .join("bin"),
        // The service runs these files as LocalSystem: a directory a user
        // may write would be theirs to run as LocalSystem.
        Profile::Windows => env.program_files.join("zeughaus"),
    }
}

fn install(request: &Request, state_dir: &Path, from: &Path, env: &Env) -> Result<String, String> {
    let profile = request.profile;
    let bin = bin_dir(request, env);
    std::fs::create_dir_all(&bin).map_err(|e| format!("cannot create {}: {e}", bin.display()))?;
    let bin = std::path::absolute(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let dirs = Dirs {
        profile,
        env,
        bin: &bin,
        state: state_dir,
    };

    // Everything is read before anything is written: a release that lacks a
    // file or a binary that does not run, or a configuration the daemon
    // would refuse, changes nothing.
    let files = render(&dirs, from)?;
    let users = match profile {
        Profile::System | Profile::Windows => mapped_users(state_dir)?,
        Profile::Desktop | Profile::Macos => Vec::new(),
    };
    let build = host::release_build(from, Product::Daemon)?;

    if profile == Profile::Windows {
        // The service's own directory, before anything is written into it.
        crate::daemon::create_state_dir(state_dir, true)?;
    }
    host::install_all(&binaries(&dirs, from))?;
    let changed = host::write_rendered(&files)?;
    after_files(&dirs, &changed, true);
    let config = InstallConfig {
        profile: profile.name().to_owned(),
        bin_dir: bin.clone(),
        feed_addr: None,
    };
    host::record(state_dir, &config, &request.channel)?;
    #[cfg(windows)]
    if profile == Profile::Windows {
        let daemon = bin.join(format!(
            "{}{}",
            Product::Daemon.binary(),
            std::env::consts::EXE_SUFFIX
        ));
        crate::daemon::service::register(&request.service, &daemon)?;
    }
    if !request.no_service {
        service(&dirs, &users, &request.service)?;
    }
    Ok(format!("[install] {} from build {build}", profile.name()))
}

/// The users `zeughausd.toml` in the daemon's state directory maps, read as
/// the root daemon reads it. A missing file maps nobody.
fn mapped_users(state_dir: &Path) -> Result<Vec<String>, String> {
    use crate::daemon::{config, users};

    let config = config::load(&state_dir.join(CONFIG), &config::Mode::Root, |name| {
        users::by_name(name).is_some()
    })?;
    Ok(config.users())
}

/// What a written file needs besides itself. `always` on an install, where
/// it is cheap to make sure; a refresh only reacts to what changed.
fn after_files(dirs: &Dirs, changed: &[PathBuf], always: bool) {
    let menu = || {
        always
            || changed
                .iter()
                .any(|path| *path == dirs.desktop_entry() || *path == dirs.icon())
    };
    match dirs.profile {
        Profile::Desktop => {
            if menu() {
                refresh_icon_cache(&dirs.data());
                quiet(
                    &mut Command::new("kbuildsycoca6"),
                    "kbuildsycoca6 failed; the menu updates on next login",
                );
            }
        }
        // Root's own KDE menu cache is nobody's: the users' menus pick the
        // entry up from /usr/local/share themselves.
        Profile::System => {
            if menu() {
                refresh_icon_cache(&dirs.data());
            }
        }
        Profile::Macos => {
            let logs = dirs.logs();
            if let Err(e) = std::fs::create_dir_all(&logs) {
                eprintln!("[install] cannot create {}: {e}", logs.display());
            }
        }
        Profile::Windows => {
            // Readable by every served user's worker, written by the
            // service's updater and the installer alone.
            #[cfg(windows)]
            if let Err(e) =
                crate::daemon::win::set_dacl(&dirs.share(), crate::daemon::win::SHARE_SDDL)
            {
                eprintln!(
                    "[install] cannot open {} to its users: {e}",
                    dirs.share().display()
                );
            }
        }
    }
}

/// A cache some other installer left in a hicolor theme is trusted by Qt as
/// long as it is valid, and it does not list this icon: the menu and the
/// task bar then show a blank one. It is refreshed, never created.
fn refresh_icon_cache(data: &Path) {
    let hicolor = data.join("icons/hicolor");
    if hicolor.join("icon-theme.cache").is_file() {
        quiet(
            Command::new("gtk-update-icon-cache")
                .args(["-f", "-t", "-q"])
                .arg(&hicolor),
            "gtk-update-icon-cache failed",
        );
    }
}

/// Runs `command` for its effect: a program that is not there is fine, one
/// that fails is said.
fn quiet(command: &mut Command, failed: &str) {
    match command.output() {
        Ok(output) if output.status.success() => {}
        Ok(_) => eprintln!("[install] {failed}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("[install] {failed}: {e}"),
    }
}

/// Starts the profile's service, or reloads it into the binary just
/// installed, and restarts the editors that run the old one. `users` are
/// the system profile's mapped users.
#[cfg(unix)]
fn service(dirs: &Dirs, users: &[String], _windows_service: &str) -> Result<(), String> {
    match dirs.profile {
        Profile::System => {
            // The daemon starts each mapped user's worker and shims in that
            // user's systemd manager, which runs without a login only with
            // linger.
            for user in users {
                let output = Command::new("loginctl")
                    .args(["enable-linger", user])
                    .output()
                    .map_err(|e| format!("cannot run loginctl: {e}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "loginctl enable-linger {user}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
            }
            let done = host::start_system_or(UNIT, "reload")?;
            eprintln!("[install] {done} {UNIT}");
            zeughaus_update::editor::restart_binary_editors(&dirs.bin.join(EDITOR));
        }
        Profile::Desktop => {
            let done = host::start_or(UNIT, "reload")?;
            eprintln!("[install] {done} {UNIT}");
            zeughaus_update::editor::restart_binary_editors(&dirs.bin.join(EDITOR));
        }
        Profile::Macos => {
            // SAFETY: getuid cannot fail.
            let domain = format!("gui/{}", unsafe { libc::getuid() });
            let target = format!("{domain}/{LABEL}");
            let loaded = Command::new("launchctl")
                .args(["print", &target])
                .output()
                .is_ok_and(|output| output.status.success());
            let mut launchctl = Command::new("launchctl");
            if loaded {
                launchctl.args(["kill", "SIGUSR1", &target]);
            } else {
                launchctl.args(["bootstrap", &domain]).arg(dirs.plist());
            }
            let output = launchctl
                .output()
                .map_err(|e| format!("cannot run launchctl: {e}"))?;
            if !output.status.success() {
                return Err(format!(
                    "launchctl: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            eprintln!(
                "[install] {} {LABEL}",
                if loaded { "reloaded" } else { "started" }
            );
            zeughaus_update::editor::restart_app_editors(&dirs.app());
        }
        Profile::Windows => {}
    }
    Ok(())
}

/// Starts the Windows service, or stops it first so that it runs the binary
/// just installed; editors keep their build until they are opened again.
#[cfg(windows)]
fn service(_: &Dirs, _: &[String], name: &str) -> Result<(), String> {
    let done = crate::daemon::service::restart(name)?;
    eprintln!("[install] {done} {name}");
    Ok(())
}

/// Writes the files of the profile `install.toml` names from the release at
/// `from`: what a new build does once, through the updater's refresh hook.
/// `state_dir` is the daemon's. Binaries and service are left alone; a
/// changed unit applies at the next start of the service.
pub fn refresh(state_dir: &Path, from: &Path) {
    match Env::from_process() {
        Ok(env) => refresh_with(state_dir, from, &env),
        Err(e) => eprintln!("[install] {e}"),
    }
}

fn refresh_with(state_dir: &Path, from: &Path, env: &Env) {
    let config = match host::load(state_dir) {
        Ok(Some(config)) => config,
        Ok(None) => return,
        Err(e) => {
            eprintln!("[install] {e}");
            return;
        }
    };
    let Some(profile) = Profile::parse(&config.profile) else {
        eprintln!(
            "[install] {}: {:?} is no profile of zeughausd",
            host::INSTALL_FILE,
            config.profile
        );
        return;
    };
    let dirs = Dirs {
        profile,
        env,
        bin: &config.bin_dir,
        state: state_dir,
    };
    let changed = match render(&dirs, from).and_then(|files| host::write_rendered(&files)) {
        Ok(changed) => changed,
        Err(e) => {
            eprintln!("[install] {e}");
            return;
        }
    };
    for path in &changed {
        eprintln!("[install] wrote {}", path.display());
    }
    after_files(&dirs, &changed, false);
    let unit_changed = changed
        .iter()
        .any(|path| Some(path) == dirs.unit().as_ref() || *path == dirs.plist());
    if unit_changed {
        let reloaded = match profile {
            Profile::System => host::systemctl_system(&["daemon-reload"]),
            Profile::Desktop => host::systemctl(&["daemon-reload"]),
            Profile::Macos | Profile::Windows => Ok(()),
        };
        if let Err(e) = reloaded {
            eprintln!("[install] {e}");
        }
        eprintln!("[install] unit changed; it applies at the next start of the service");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            root: PathBuf::from("/"),
            home: PathBuf::from("/home/u"),
            config: PathBuf::from("/home/u/.config"),
            data: PathBuf::from("/home/u/.local/share"),
            cargo_home: None,
            program_data: PathBuf::from("/ProgramData"),
            program_files: PathBuf::from("/Program Files"),
        }
    }

    fn dirs<'a>(profile: Profile, env: &'a Env, bin: &'a Path) -> Dirs<'a> {
        Dirs {
            profile,
            env,
            bin,
            state: Path::new("/var/lib/zeughausd"),
        }
    }

    #[test]
    fn the_system_profile_puts_its_files_where_every_user_reads_them() {
        let env = env();
        let steps = file_steps(&dirs(Profile::System, &env, Path::new("/usr/local/bin")));
        let find = |share: &str| steps.iter().find(|step| step.share == share).unwrap();
        assert_eq!(
            find("deploy/zeughausd.service").to,
            Path::new("/etc/systemd/system/zeughausd.service")
        );
        let vm = find("vm/win11/vm.sh");
        assert_eq!(
            (vm.to.as_path(), vm.mode),
            (Path::new("/usr/local/lib/zeughausd/vm/win11/vm.sh"), 0o755)
        );
        assert_eq!(find("vm/win11/setup.ps1").mode, 0o644);
        // Every user's worker reads it, so it is not private to root.
        let ssh = find("deploy/runner/ssh_config");
        assert_eq!(
            (ssh.to.as_path(), ssh.mode),
            (
                Path::new("/etc/ssh/ssh_config.d/zeughaus-win11.conf"),
                0o644
            )
        );
        assert_eq!(
            find("deploy/net.doodleshnookie.Zeughaus.desktop").to,
            Path::new("/usr/local/share/applications/net.doodleshnookie.Zeughaus.desktop")
        );
    }

    #[test]
    fn the_desktop_profile_puts_its_files_under_the_users_home() {
        let env = env();
        let steps = file_steps(&dirs(
            Profile::Desktop,
            &env,
            Path::new("/home/u/.cargo/bin"),
        ));
        let find = |share: &str| steps.iter().find(|step| step.share == share).unwrap();
        assert_eq!(
            find("deploy/desktop/zeughausd.service").to,
            Path::new("/home/u/.config/systemd/user/zeughausd.service")
        );
        assert_eq!(
            find("zeughaus/assets/icon/zeughaus.svg").to,
            Path::new(
                "/home/u/.local/share/icons/hicolor/scalable/apps/net.doodleshnookie.Zeughaus.svg"
            )
        );
        assert!(!steps.iter().any(|step| step.share.starts_with("vm/")));
    }

    #[test]
    fn the_windows_profile_is_a_service_with_its_state_under_program_data() {
        let env = env();
        let args = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let request = parse(&args("windows")).unwrap();
        assert_eq!(request.service, "zeughausd");
        // LocalSystem runs these binaries: only the administrators write
        // there.
        assert_eq!(bin_dir(&request, &env), env.program_files.join("zeughaus"));
        let state = default_state_dir(&request, &env);
        assert_eq!(state, env.program_data.join("zeughausd"));
        let bin = bin_dir(&request, &env);
        let steps = file_steps(&Dirs {
            profile: Profile::Windows,
            env: &env,
            bin: &bin,
            state: &state,
        });
        assert_eq!(
            steps,
            [FileStep {
                share: "deploy/windows/maintain.toml",
                to: state.join("share").join("maintain.toml"),
                mode: 0o644,
            }]
        );
        // A second service beside it keeps its own state and binaries.
        let trial = parse(&args("windows --service zeughausd-try --bin-dir /try/bin")).unwrap();
        assert_eq!(trial.service, "zeughausd-try");
        assert_eq!(
            default_state_dir(&trial, &env),
            env.program_data.join("zeughausd-try")
        );
        assert_eq!(bin_dir(&trial, &env), Path::new("/try/bin"));
    }

    #[test]
    fn every_profile_puts_the_client_beside_the_daemon() {
        let env = env();
        let bin = Path::new("/b");
        let from = Path::new("/r");
        for profile in [
            Profile::System,
            Profile::Desktop,
            Profile::Macos,
            Profile::Windows,
        ] {
            let binaries = binaries(&dirs(profile, &env, bin), from);
            let daemon = &binaries[0].1;
            let cli = &binaries[1].1;
            assert_eq!(daemon.parent(), cli.parent(), "{profile:?}");
            assert_eq!(
                cli.file_name().unwrap().to_string_lossy(),
                format!("zeughaus-cli{}", std::env::consts::EXE_SUFFIX)
            );
        }
        let macos = binaries(&dirs(Profile::Macos, &env, bin), from);
        assert_eq!(
            macos[2],
            (
                from.join("Zeughaus.app"),
                env.home.join("Applications/Zeughaus.app")
            )
        );
    }

    /// Unix paths: the profiles whose files carry them are unix ones.
    #[cfg(unix)]
    #[test]
    fn placeholders_are_filled_in_from_the_profile() {
        let env = Env {
            home: PathBuf::from("/Users/u"),
            ..env()
        };
        let values = values(&dirs(
            Profile::Macos,
            &env,
            Path::new("/Users/u/.cargo/bin"),
        ));
        let pairs: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let plist = "<string>@BINDIR@/zeughausd</string><string>serve</string>\
                     <string>@LOGS@/zeughausd.log</string><string>@BINDIR@:/usr/bin</string>";
        assert_eq!(
            host::render(plist, &pairs),
            "<string>/Users/u/.cargo/bin/zeughausd</string><string>serve</string>\
             <string>/Users/u/Library/Logs/zeughausd.log</string>\
             <string>/Users/u/.cargo/bin:/usr/bin</string>"
        );
    }

    #[test]
    fn the_command_line_names_a_profile_and_its_flags() {
        let args = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let request = parse(&args("system --channel nightly --bin-dir /opt/zh")).unwrap();
        assert_eq!(request.profile, Profile::System);
        assert_eq!(request.channel, "nightly");
        assert_eq!(request.bin_dir.as_deref(), Some(Path::new("/opt/zh")));
        assert!(!request.no_service);
        assert_eq!(parse(&args("desktop")).unwrap().channel, "dev");
        assert!(parse(&args("desktop --no-service")).unwrap().no_service);
        // The daemon listens where zeughausd.toml says.
        assert!(parse(&args("desktop --feed-addr 10.8.0.1:7443")).is_err());
        assert!(parse(&args("service")).is_err());
        assert!(parse(&args("windows --service")).is_err());
        assert!(parse(&args("desktop --channel")).is_err());
        assert!(parse(&[]).is_err());
    }

    /// Tests that write files: the integration tier.
    #[cfg(target_os = "linux")]
    mod io {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        /// An unpacked release, a root and a home in one temporary
        /// directory.
        struct Fixture {
            root: PathBuf,
        }

        impl Fixture {
            fn new(tag: &str) -> Fixture {
                let root = std::env::temp_dir()
                    .join(format!("zeughaus-install-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                let release = root.join("release");
                std::fs::create_dir_all(&release).unwrap();
                let daemon = release.join("zeughausd");
                std::fs::write(
                    &daemon,
                    "#!/bin/sh\n[ \"$1\" = version ] && echo '1.2.3 build 42'\n",
                )
                .unwrap();
                std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
                std::fs::write(release.join("zeughaus-cli"), "client").unwrap();
                std::fs::write(release.join("zeughaus"), "editor").unwrap();
                let fx = Fixture { root };
                for (share, _) in VM_FILES {
                    fx.share(share, &format!("{share} body"));
                }
                fx.share("deploy/runner/ssh_config", "Host win11-ci\n");
                fx.share(
                    "deploy/zeughausd.service",
                    "ExecStart=@BINDIR@/zeughausd serve\n",
                );
                fx.share(
                    "deploy/net.doodleshnookie.Zeughaus.desktop",
                    "Exec=@BINDIR@/zeughaus\n",
                );
                fx.share("zeughaus/assets/icon/zeughaus.svg", "<svg/>");
                fx
            }

            fn share(&self, path: &str, text: &str) {
                let path = self.root.join("release/share").join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }

            fn env(&self) -> Env {
                let home = self.root.join("home");
                Env {
                    root: self.root.join("sys"),
                    config: home.join(".config"),
                    data: home.join(".local/share"),
                    cargo_home: None,
                    program_data: self.root.join("ProgramData"),
                    program_files: self.root.join("Program Files"),
                    home,
                }
            }

            fn state(&self) -> PathBuf {
                self.root.join("sys/var/lib/zeughausd")
            }

            fn text(&self, relative: &str) -> String {
                std::fs::read_to_string(self.root.join(relative)).unwrap()
            }

            fn mode(&self, relative: &str) -> u32 {
                std::fs::metadata(self.root.join(relative))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777
            }

            fn install(&self, args: &str) -> Result<String, String> {
                let args: Vec<String> = args.split(' ').map(str::to_owned).collect();
                install(
                    &parse(&args).unwrap(),
                    &self.state(),
                    &self.root.join("release"),
                    &self.env(),
                )
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn the_system_profile_writes_every_file_with_its_mode() {
            let fx = Fixture::new("system");
            let answer = fx.install("system --no-service").unwrap();
            assert_eq!(answer, "[install] system from build 42");

            for binary in ["zeughausd", "zeughaus-cli", "zeughaus"] {
                assert_eq!(fx.mode(&format!("sys/usr/local/bin/{binary}")), 0o755);
            }
            assert!(fx.text("sys/usr/local/bin/zeughausd").contains("build 42"));
            assert_eq!(fx.text("sys/usr/local/bin/zeughaus-cli"), "client");
            assert_eq!(
                fx.text("sys/usr/local/lib/zeughausd/vm/win11/vm.sh"),
                "vm/win11/vm.sh body"
            );
            assert_eq!(fx.mode("sys/usr/local/lib/zeughausd/vm/win11/vm.sh"), 0o755);
            assert_eq!(
                fx.mode("sys/usr/local/lib/zeughausd/vm/win11/autounattend.xml"),
                0o644
            );
            assert_eq!(
                fx.text("sys/etc/ssh/ssh_config.d/zeughaus-win11.conf"),
                "Host win11-ci\n"
            );
            assert_eq!(
                fx.mode("sys/etc/ssh/ssh_config.d/zeughaus-win11.conf"),
                0o644
            );
            let bin = fx.root.join("sys/usr/local/bin");
            assert_eq!(
                fx.text("sys/etc/systemd/system/zeughausd.service"),
                format!("ExecStart={}/zeughausd serve\n", bin.display())
            );
            assert_eq!(
                fx.text("sys/usr/local/share/applications/net.doodleshnookie.Zeughaus.desktop"),
                format!("Exec={}/zeughaus\n", bin.display())
            );
            assert_eq!(
                fx.text("sys/var/lib/zeughausd/update.toml"),
                "channel = \"dev\"\n"
            );
            let config = host::load(&fx.state()).unwrap().unwrap();
            assert_eq!(config.profile, "system");
            assert_eq!(config.bin_dir, bin);
            assert_eq!(config.feed_addr, None);
        }

        #[test]
        fn a_release_without_a_file_or_the_client_installs_nothing() {
            let fx = Fixture::new("incomplete");
            std::fs::remove_file(fx.root.join("release/share/deploy/runner/ssh_config")).unwrap();
            let err = fx.install("system --no-service").unwrap_err();
            assert_eq!(err, "the release has no share/deploy/runner/ssh_config");
            assert!(!fx.root.join("sys/usr/local/bin/zeughausd").exists());
            assert!(!fx.state().join("install.toml").exists());

            // The daemon is not put in place without its client.
            fx.share("deploy/runner/ssh_config", "Host win11-ci\n");
            std::fs::remove_file(fx.root.join("release/zeughaus-cli")).unwrap();
            let err = fx.install("system --no-service").unwrap_err();
            assert!(err.contains("zeughaus-cli"), "{err}");
            assert!(!fx.root.join("sys/usr/local/bin/zeughausd").exists());
            assert!(
                !fx.root
                    .join("sys/etc/systemd/system/zeughausd.service")
                    .exists()
            );
        }

        #[test]
        fn a_configuration_the_daemon_would_refuse_installs_nothing() {
            let fx = Fixture::new("config");
            std::fs::create_dir_all(fx.state()).unwrap();
            std::fs::write(fx.state().join(CONFIG), "listen = [\"nowhere\"]\n").unwrap();
            let err = fx.install("system --no-service").unwrap_err();
            assert!(err.contains("zeughausd.toml"), "{err}");
            assert!(!fx.root.join("sys/usr/local/bin/zeughausd").exists());
        }

        #[test]
        fn a_new_build_rewrites_the_files_of_the_installed_profile() {
            let fx = Fixture::new("refresh");
            fx.install("system --no-service").unwrap();
            fx.share("deploy/runner/ssh_config", "Host win11-ci\n    Port 2222\n");
            refresh_with(&fx.state(), &fx.root.join("release"), &fx.env());
            assert_eq!(
                fx.text("sys/etc/ssh/ssh_config.d/zeughaus-win11.conf"),
                "Host win11-ci\n    Port 2222\n"
            );
            assert_eq!(
                fx.mode("sys/etc/ssh/ssh_config.d/zeughaus-win11.conf"),
                0o644
            );
        }
    }
}

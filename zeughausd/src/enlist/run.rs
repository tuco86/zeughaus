//! One assignment, from staging to its end, and the delivery of its log.
//!
//! An `Assign` is prepared on a thread of its own: the mirror is fetched, the
//! commit pinned, the inputs and secrets staged, the scripts rendered and the
//! run started as a job of this runner's [`JobHost`]. From the start on, the
//! run is described by `assigned/<run>.json`; a restarted runner finds it
//! there, reattaches the terminal (the mux does that) and goes on
//! delivering.
//!
//! The CI's copy of the log is the run's `wal` file byte for byte: a
//! delivery thread per run sends it in chunks from the offset the CI reported
//! at the last welcome, and sends the end of the run only after the file has
//! stopped growing. Nothing here remembers what the CI acknowledged beyond
//! the connection that is up: after a loss, the next welcome says it again.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeughaus_job::{
    JobSpec, ProcessHost, RunExit, RunHandle, RunKind, read_run_end, record_run_end,
};
use zeughaus_link::enlist::{
    Assignment, FromRunner, Input, InputSource, MAX_OUTPUT_CHUNK, MAX_SESSION_REQUEST_BYTES,
    MAX_STATES, Place, RunEnd, SESSION_REQUEST_FILE, SessionRequest, StateOutcome, StateResult,
    StateSave, Upload, parse_run_id, run_id,
};
use zeughaus_link::files::{read_json, write_atomic, write_json};
use zeughaus_link::manual::{MAX_MANUAL_DIRS, valid_dir_name};
use zeughaus_link::names::valid_name;

use super::cleanup;
use super::launch::{self, Launch, Target};
use super::mask::Masker;
use super::stage;
use super::{
    Executor, RunCtl, artifacts_dir, assigned_dir, git, lock, mirror_dir, now_secs, work_dir,
};

/// How often a run's log is looked at for new bytes.
const LOG_POLL: Duration = Duration::from_millis(200);

/// Passes without growth after a run ended before its end is sent: the
/// last output can still be on its way into the log when the child is gone.
const SETTLE_PASSES: u32 = 3;

/// How often a recovered run's exit record is looked for.
const RECOVERY_POLL: Duration = Duration::from_secs(2);

/// How often an assignment waits for the runner to stop being held.
const HELD_POLL: Duration = Duration::from_secs(1);

/// Shorter secret values are not masked: they would blank ordinary output.
const MIN_MASK_BYTES: usize = 4;

/// What `<state>/ci/assigned/<run>.json` holds. Secrets and the fetch token
/// are not in it: they are not needed once the run started, and a file that
/// stays for days is not where they belong.
#[derive(Debug, Serialize, Deserialize)]
struct Assigned {
    assignment: Assignment,
    run_dir: PathBuf,
    started: u64,
    end: Option<RunEnd>,
}

/// Why a run did not start.
enum Prep {
    Failed(String),
    /// The CI asked for it to end before it started.
    Aborted,
}

impl From<String> for Prep {
    fn from(message: String) -> Prep {
        Prep::Failed(message)
    }
}

/// A run that started.
struct Started {
    handle: Box<dyn RunHandle>,
    run_dir: PathBuf,
    started: u64,
}

fn check_abort(ctl: &RunCtl) -> Result<(), Prep> {
    if ctl.abort.load(Ordering::SeqCst) {
        Err(Prep::Aborted)
    } else {
        Ok(())
    }
}

/// The assignment is the CI's, and its names become paths here.
fn validate(a: &Assignment) -> Result<(), String> {
    let names_ok = valid_name(&a.repo) && valid_name(&a.job);
    if !names_ok || a.run != run_id(&a.repo, a.number, &a.job) {
        return Err(format!("malformed assignment for run {:?}", a.run));
    }
    // The workspace is named after the place, so the image or machine name
    // becomes a path component as well.
    let workspace = a.place.workspace();
    if !valid_name(&workspace) {
        return Err(format!("{workspace:?} is not a workspace name"));
    }
    if a.sha.is_empty() || !a.sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{:?} is not a commit", a.sha));
    }
    // The file is a name inside `.zeughaus-ci/`, quoted into a script.
    if a.file.is_empty() || a.file.contains('/') || a.file.starts_with('.') {
        return Err(format!("{:?} is not a job file name", a.file));
    }
    // A Windows runner has neither containers nor machines, and no `sh`.
    if cfg!(windows) && (a.place != Place::Host || a.interpreter != "powershell") {
        return Err(format!(
            "a Windows runner runs .ps1 jobs on its own host, not {}",
            a.file
        ));
    }
    if let Some(upload) = &a.upload {
        validate_upload(a, upload)?;
    }
    if a.state.len() > MAX_STATES {
        return Err(format!("more than {MAX_STATES} states"));
    }
    for mount in &a.state {
        if !valid_name(&mount.name) {
            return Err(format!("{:?} is not a state name", mount.name));
        }
    }
    if !a.state.is_empty() && matches!(a.place, Place::Machine { .. }) {
        return Err("state is kept on a runner's host or in a container".to_owned());
    }
    Ok(())
}

/// The names of a manual run's sibling checkouts become directories below its
/// workspace and the commits of all its checkouts arguments of git: both are
/// the CI's words.
fn validate_upload(a: &Assignment, upload: &Upload) -> Result<(), String> {
    // A machine's workspace is one bundle, copied into the guest.
    if !matches!(a.place, Place::Host | Place::Container { .. }) {
        return Err("a manual run runs on a host or in a container".to_owned());
    }
    if upload.dirs.is_empty() || upload.dirs.len() > MAX_MANUAL_DIRS {
        return Err(format!(
            "{} checkouts are not in 1..={MAX_MANUAL_DIRS}",
            upload.dirs.len()
        ));
    }
    for dir in &upload.dirs {
        if !valid_dir_name(&dir.dir) {
            return Err(format!("{:?} is not a checkout directory name", dir.dir));
        }
        if dir.sha.is_empty() || !dir.sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("{:?} is not a commit", dir.sha));
        }
    }
    Ok(())
}

/// What `CI_SIBLINGS` names in a manual run: the directory of the workspace
/// that holds its sibling checkouts, at the path the job sees it. Only a host
/// and a container get here: `validate` refuses an upload for a machine.
fn siblings_var(place: &Place, workspace: &Path) -> String {
    match place {
        Place::Container { .. } => format!("/work/{}", launch::SIBLINGS_DIR),
        Place::Host | Place::Machine { .. } => workspace
            .join(launch::SIBLINGS_DIR)
            .to_string_lossy()
            .into_owned(),
    }
}

/// What `CI_STATE` names: the directory that holds a directory per store, at
/// the path the job sees it. The run directory is mounted at `/ci/run` in a
/// container; `validate` refuses state on a machine.
fn state_var(place: &Place, run_dir: &Path) -> String {
    match place {
        Place::Container { .. } => "/ci/run/state".to_owned(),
        Place::Host | Place::Machine { .. } => run_dir.join("state").to_string_lossy().into_owned(),
    }
}

/// The file a `done` follower's upstream results are written to.
const UPSTREAM_RESULTS_FILE: &str = "upstream-results.json";

/// Where the upstream results go: the file on this host, and
/// `CI_UPSTREAM_RESULTS` as the job sees it. A container mounts the run
/// directory at `/ci/run`; a machine's file goes into `<run>/vm/` with
/// `inner.ps1`, which the launcher copies into the guest's run directory.
fn upstream_results_path(place: &Place, run_dir: &Path, run: &str) -> (PathBuf, String) {
    match place {
        Place::Host => {
            let file = run_dir.join(UPSTREAM_RESULTS_FILE);
            let var = file.to_string_lossy().into_owned();
            (file, var)
        }
        Place::Container { .. } => (
            run_dir.join(UPSTREAM_RESULTS_FILE),
            format!("/ci/run/{UPSTREAM_RESULTS_FILE}"),
        ),
        Place::Machine { .. } => (
            run_dir.join("vm").join(UPSTREAM_RESULTS_FILE),
            format!(r"{}\{UPSTREAM_RESULTS_FILE}", launch::guest_run_dir(run)),
        ),
    }
}

/// The run id as one path component of `<state>/ci/`.
pub(super) fn safe_run(run: &str) -> bool {
    !run.contains('/') && parse_run_id(run).is_some()
}

/// Removes a run's `inputs/`, which a container job may have left files in.
fn remove_inputs(inputs: &Path) {
    if let Err(e) = cleanup::remove_tree(inputs) {
        eprintln!("[enlist] cannot remove {}: {e}", inputs.display());
    }
}

/// Removes a run's `state/`, saved or not.
fn remove_state(state: &Path) {
    if let Err(e) = cleanup::remove_tree(state) {
        eprintln!("[enlist] cannot remove {}: {e}", state.display());
    }
}

/// The session request in a run's output directory `output`. The job
/// writes the file, so a symlink is refused: it would read a file of the
/// runner's host into a plan.
fn read_session_request(output: &Path) -> Option<SessionRequest> {
    let path = output.join(SESSION_REQUEST_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(SessionRequest::Refused(format!(
                "cannot read {SESSION_REQUEST_FILE}: {e}"
            )));
        }
    };
    if !meta.file_type().is_file() {
        return Some(SessionRequest::Refused(format!(
            "{SESSION_REQUEST_FILE} is not a regular file"
        )));
    }
    if meta.len() > MAX_SESSION_REQUEST_BYTES as u64 {
        return Some(SessionRequest::Refused(format!(
            "{SESSION_REQUEST_FILE} is {} bytes, at most {MAX_SESSION_REQUEST_BYTES}",
            meta.len()
        )));
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => {
            return Some(SessionRequest::Refused(format!(
                "cannot read {SESSION_REQUEST_FILE}: {e}"
            )));
        }
    };
    Some(match String::from_utf8(bytes) {
        Ok(text) => SessionRequest::Body(text),
        Err(_) => SessionRequest::Refused(format!("{SESSION_REQUEST_FILE} is not UTF-8")),
    })
}

impl Executor {
    /// Takes an assignment. Returns at once: the work runs on a thread, and
    /// a run id that is already known is ignored, which is what a CI that
    /// assigned again after a reconnect gets.
    pub fn assign(self: &Arc<Self>, mut assignment: Assignment) {
        // Taken before the assignment is kept: the persisted one never holds
        // the wrapping token.
        let handoff = assignment.handoff.take();
        let token = assignment.fetch_token.take();
        let run = assignment.run.clone();
        let ctl = Arc::new(RunCtl::new(assignment));
        {
            let mut runs = lock(&self.runs);
            if runs.contains_key(&run) {
                eprintln!("[enlist] {run}: assigned again while known; ignored");
                return;
            }
            runs.insert(run.clone(), Arc::clone(&ctl));
        }
        let exec = Arc::clone(self);
        let thread_run = run.clone();
        let spawned = std::thread::Builder::new()
            .name("zeughaus-enlist-job".into())
            .spawn(move || {
                let run = thread_run;
                // The hand-off is redeemed first: a wrapping token is good
                // for one use within minutes, and a stolen one stops the run.
                let secrets = match handoff.as_ref().map(super::handoff::redeem) {
                    None => Ok(Vec::new()),
                    Some(redeemed) => redeemed,
                };
                let prepared = secrets.map_err(Prep::Failed).and_then(|secrets| {
                    let mut masks: Vec<Vec<u8>> = secrets
                        .iter()
                        .map(|(_, value)| value.as_bytes().to_vec())
                        .filter(|value| value.len() >= MIN_MASK_BYTES)
                        .collect();
                    masks.sort_by_key(|value| std::cmp::Reverse(value.len()));
                    let _ = ctl.masks.set(masks);
                    exec.prepare(&ctl, &secrets, token.as_deref())
                });
                match prepared {
                    Ok(started) => exec.supervise(&ctl, started),
                    Err(prep) => {
                        let message = match prep {
                            Prep::Failed(message) => message,
                            Prep::Aborted => "killed before it started".to_owned(),
                        };
                        eprintln!("[enlist] {run}: {message}");
                        lock(&exec.runs).remove(&run);
                        exec.drop_prefetch(&run);
                        exec.send(FromRunner::StartFailed { run, message });
                    }
                }
            });
        if let Err(e) = spawned {
            // Called from the connection's task: nothing here may block.
            eprintln!("[enlist] cannot start a thread for the assignment: {e}");
            lock(&self.runs).remove(&run);
            self.drop_prefetch(&run);
            let tx = lock(&self.link).tx.clone();
            if let Some(tx) = tx {
                let _ = tx.try_send(FromRunner::StartFailed {
                    run,
                    message: format!("cannot start a thread: {e}"),
                });
            }
        }
    }

    /// Ends a run, or keeps one that has not started from starting.
    pub fn kill(&self, run: &str) {
        let Some(ctl) = self.ctl(run) else {
            return;
        };
        ctl.abort.store(true, Ordering::SeqCst);
        if let Some(run_dir) = ctl.running_in()
            && let Err(e) = self.host.kill_run(&run_dir)
        {
            eprintln!("[enlist] {run}: cannot kill: {e}");
        }
    }

    /// The CI is done with `run`: its record and its delivery thread go. The
    /// artifact set stays until the CI's `DropArtifacts`, and the run's
    /// inputs go with the run, neither of them here.
    pub fn forget(&self, run: &str) {
        if let Some(ctl) = lock(&self.runs).remove(run) {
            ctl.forgotten.store(true, Ordering::SeqCst);
        }
        if safe_run(run) {
            let _ = std::fs::remove_file(assigned_dir(&self.state_dir).join(format!("{run}.json")));
        }
        // What was fetched early for the run and never staged.
        self.drop_prefetch(run);
    }

    /// Everything up to and including the start of the process.
    fn prepare(
        self: &Arc<Self>,
        ctl: &Arc<RunCtl>,
        secrets: &[(String, String)],
        token: Option<&str>,
    ) -> Result<Started, Prep> {
        let a = &ctl.assignment;
        validate(a)?;
        // A held runner starts nothing new; the assignment waits for it to be
        // released (or killed).
        while self.host.held() {
            check_abort(ctl)?;
            std::thread::sleep(HELD_POLL);
        }
        check_abort(ctl)?;
        let mirror = mirror_dir(&self.state_dir, &a.repo);
        // A manual run has its commits in bundles the CI stored, not on the
        // forge.
        if a.upload.is_none() {
            // Jobs of one pipeline start together, and two fetches into one
            // mirror refuse each other's ref updates. A commit is immutable:
            // one the mirror already holds needs no fetch at all.
            let mirror_lock = self.mirror_lock(&a.repo);
            let _guard = lock(&mirror_lock);
            if !git::has_commit(&mirror, &a.sha) {
                git::fetch_mirror(&mirror, &a.url, &a.fetch_user, token)?;
                if !git::has_commit(&mirror, &a.sha) {
                    return Err(Prep::Failed(format!(
                        "commit {} is not on the forge",
                        a.sha
                    )));
                }
            }
            git::pin_commit(&mirror, a.number, &a.sha)?;
        }
        check_abort(ctl)?;

        let run_dir = self.host.new_run_dir()?;
        if let Some(upload) = &a.upload
            && let Err(prep) = self.stage_bundles(ctl, upload, &run_dir)
        {
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err(prep);
        }

        let secret_dir = match stage::secret_dir(&self.state_dir, &a.run) {
            Ok(dir) => dir,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&run_dir);
                return Err(Prep::Failed(e));
            }
        };
        match self.stage_and_spawn(ctl, &mirror, &run_dir, &secret_dir, secrets) {
            Ok(started) => Ok(started),
            Err(prep) => {
                // Nothing ran: the launcher that would remove the secrets
                // never did.
                let _ = std::fs::remove_dir_all(&secret_dir);
                let _ = std::fs::remove_dir_all(&run_dir);
                Err(prep)
            }
        }
    }

    /// Downloads the bundles of a manual run into `<run>/bundles/`.
    fn stage_bundles(
        self: &Arc<Self>,
        ctl: &RunCtl,
        upload: &Upload,
        run_dir: &Path,
    ) -> Result<(), Prep> {
        for (index, _) in (0u32..).zip(&upload.dirs) {
            let dest = launch::bundle_file(run_dir, index);
            self.fetch_manual_bundle(&ctl.assignment.run, index, &dest)
                .map_err(|e| {
                    Prep::Failed(format!(
                        "cannot download bundle {index} of the manual run: {e}"
                    ))
                })?;
            check_abort(ctl)?;
        }
        Ok(())
    }

    fn stage_and_spawn(
        self: &Arc<Self>,
        ctl: &Arc<RunCtl>,
        mirror: &Path,
        run_dir: &Path,
        secret_dir: &Path,
        secrets: &[(String, String)],
    ) -> Result<Started, Prep> {
        let a = &ctl.assignment;
        let started = now_secs();
        let inputs = run_dir.join("inputs");
        std::fs::create_dir_all(&inputs).map_err(|e| format!("cannot create inputs: {e}"))?;
        self.stage_inputs(&a.run, &inputs, &a.inputs)?;
        check_abort(ctl)?;
        self.stage_state(ctl, run_dir)?;

        let place_dir = a.place.workspace();
        let workspace = work_dir(&self.state_dir, &a.repo, &place_dir);
        // Held until the run ends: the budget sweep that another run's end
        // starts must not remove the workspace this run checks out into.
        let claim = self.workspaces.for_run(workspace.clone());
        let (cpus, workspace_var, output_var, inputs_var) = match &a.place {
            Place::Host => (
                self.cpus,
                workspace.to_string_lossy().into_owned(),
                run_dir.join("artifacts").to_string_lossy().into_owned(),
                inputs.to_string_lossy().into_owned(),
            ),
            Place::Container { .. } => {
                let containers = self
                    .config
                    .containers
                    .as_ref()
                    .filter(|_| self.containers)
                    .ok_or_else(|| format!("runner {} offers no containers", self.config.name))?;
                (
                    containers.cpus,
                    "/work".to_owned(),
                    "/ci/run/artifacts".to_owned(),
                    "/ci/inputs".to_owned(),
                )
            }
            Place::Machine { name } => {
                let vm = self.machine(name)?;
                let guest = launch::guest_run_dir(&a.run);
                (
                    vm.cpus(),
                    launch::guest_workspace(&a.repo, &place_dir),
                    format!(r"{guest}\out"),
                    format!(r"{guest}\in"),
                )
            }
        };
        let mut env = a.env.clone();
        env.extend([
            ("CI_WORKSPACE".to_owned(), workspace_var),
            ("CI_OUTPUT".to_owned(), output_var),
            ("CI_INPUTS".to_owned(), inputs_var),
            ("CI_CPUS".to_owned(), cpus.to_string()),
            ("CARGO_BUILD_JOBS".to_owned(), cpus.to_string()),
        ]);
        // The other checkouts of a manual run, for a job that links to them.
        if a.upload.is_some() {
            env.push(("CI_SIBLINGS".to_owned(), siblings_var(&a.place, &workspace)));
        }
        if !a.state.is_empty() {
            env.push(("CI_STATE".to_owned(), state_var(&a.place, run_dir)));
        }
        if let Some(results) = &a.upstream_results {
            let (file, var) = upstream_results_path(&a.place, run_dir, &a.run);
            write_atomic(&file, results.as_bytes())?;
            env.push(("CI_UPSTREAM_RESULTS".to_owned(), var));
        }

        let write = |path: &Path, text: &str| write_atomic(path, text.as_bytes());
        // Owned here because the launcher's target borrows them.
        let containers = self.config.containers.clone().unwrap_or_default();
        let images_lock = cleanup::images_lock_path(&self.state_dir);
        let vm = match &a.place {
            Place::Machine { name } => Some(self.machine(name)?),
            _ => None,
        };
        let ssh_host = vm.as_ref().map(|vm| vm.ssh_host().to_owned());
        let mut host_env = Vec::new();
        let target = match &a.place {
            Place::Container { image, tag } => {
                let mut file_env = env;
                file_env.push(("ZEUGHAUS_RUN_DIR".to_owned(), "/ci/run".to_owned()));
                file_env.extend(secrets.iter().cloned());
                stage::write_secret(&secret_dir.join("env"), &launch::env_file(&file_env))?;
                Target::Container {
                    engine: stage::Engine::host(),
                    workspace: &workspace,
                    image,
                    tag,
                    cpus: containers.cpus,
                    memory: &containers.memory,
                    runner: &self.exe,
                    images_lock: &images_lock,
                }
            }
            Place::Machine { .. } => {
                let mut remote_env = env;
                remote_env.extend(secrets.iter().cloned());
                git::bundle(mirror, a.number, &run_dir.join("src.bundle"))?;
                stage::write_secret(&secret_dir.join("env.ps1"), &launch::env_ps1(&remote_env))?;
                write(&run_dir.join("vm").join("inner.ps1"), &launch::inner_ps1(a))?;
                Target::WindowsVm {
                    ssh_host: ssh_host.as_deref().unwrap_or_default(),
                }
            }
            Place::Host => {
                if cfg!(windows) {
                    stage::write_secret(&secret_dir.join("env.ps1"), &launch::env_ps1(secrets))?;
                } else {
                    stage::write_secret(&secret_dir.join("env.sh"), &launch::env_sh(secrets))?;
                }
                host_env = env;
                Target::Host {
                    workspace: &workspace,
                }
            }
        };
        let (program, args) = if cfg!(windows) {
            // `validate` let only host jobs through.
            let script = run_dir.join("launch.ps1");
            let rendered = launch::launch_ps1(a, secret_dir, mirror, &workspace, &self.exe);
            write(&script, &rendered)?;
            let args = [
                "-NoLogo",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]
            .into_iter()
            .map(str::to_owned)
            .chain([script.to_string_lossy().into_owned()])
            .collect();
            (launch::windows_powershell(), args)
        } else {
            let script = run_dir.join("launch.sh");
            let rendered = launch::launch_sh(&Launch {
                assignment: a,
                run_dir,
                secret_dir,
                mirror,
                target,
            });
            write(&script, &rendered)?;
            if vm.is_none() {
                let exe = matches!(a.place, Place::Host).then_some(self.exe.as_path());
                write(&run_dir.join("inner.sh"), &launch::inner_sh(a, exe))?;
                // Apple's containers set their clock from the host's before
                // the job starts.
                if matches!(a.place, Place::Container { .. })
                    && stage::Engine::host() == stage::Engine::Apple
                {
                    write(&run_dir.join("clock.sh"), launch::clock_sh())?;
                }
            }
            (
                "/bin/sh".to_owned(),
                vec![script.to_string_lossy().into_owned()],
            )
        };
        check_abort(ctl)?;

        // Booting takes minutes; the lease it takes is given back on any
        // failure from here on.
        if let Some(vm) = &vm {
            vm.acquire()?;
        }
        let spec = JobSpec {
            label: format!("{}/{} #{}", a.repo, a.job, a.number),
            program,
            args,
            env: host_env,
            cwd: Some(run_dir.to_path_buf()),
            run_dir: run_dir.to_path_buf(),
            started,
            artifacts: Vec::new(),
            kind: RunKind::CiJob,
        };
        let handle = match self.host.spawn(spec) {
            Ok(handle) => handle,
            Err(e) => {
                if let Some(vm) = &vm {
                    vm.release();
                }
                return Err(Prep::Failed(e));
            }
        };

        *lock(&ctl.live) = Some(run_dir.to_path_buf());
        *lock(&ctl.workspace) = Some(claim);
        let assigned = Assigned {
            assignment: a.clone(),
            run_dir: run_dir.to_path_buf(),
            started,
            end: None,
        };
        if let Err(e) = write_json(&self.assigned_path(&a.run), &assigned) {
            // The run is going; a restart of this process would lose track
            // of it, which is worth a line and not worth stopping it.
            eprintln!("[enlist] {}: {e}", a.run);
        }
        self.send(FromRunner::Started { run: a.run.clone() });
        self.deliver_log(ctl, run_dir);
        if ctl.abort.load(Ordering::SeqCst)
            && let Err(e) = self.host.kill_run(run_dir)
        {
            eprintln!("[enlist] {}: cannot kill: {e}", a.run);
        }
        Ok(Started {
            handle,
            run_dir: run_dir.to_path_buf(),
            started,
        })
    }

    /// The lock that serializes changes to `repo`'s mirror.
    fn mirror_lock(&self, repo: &str) -> Arc<Mutex<()>> {
        Arc::clone(lock(&self.mirrors).entry(repo.to_owned()).or_default())
    }

    fn assigned_path(&self, run: &str) -> PathBuf {
        assigned_dir(&self.state_dir).join(format!("{run}.json"))
    }

    fn machine(&self, name: &str) -> Result<Arc<super::machine::Vm>, String> {
        self.machines
            .get(name)
            .cloned()
            .ok_or_else(|| format!("runner {} offers no machine {name}", self.config.name))
    }

    /// Puts each store the run keeps under `state/<name>`: the version the
    /// CI named, or an empty directory for a store without one.
    fn stage_state(self: &Arc<Self>, ctl: &RunCtl, run_dir: &Path) -> Result<(), Prep> {
        let a = &ctl.assignment;
        for mount in &a.state {
            let dest = run_dir.join("state").join(&mount.name);
            match mount.version {
                None => std::fs::create_dir_all(&dest)
                    .map_err(|e| format!("cannot create {}: {e}", dest.display()))?,
                Some(v) => {
                    let restored = self.restore_state(a, mount, v, &dest).map_err(|e| {
                        Prep::Failed(format!("cannot restore state {} #{v}: {e}", mount.name))
                    })?;
                    eprintln!(
                        "[enlist] {}: state {} #{v} restored ({} bytes, {} moved)",
                        a.run, mount.name, restored.bytes, restored.moved
                    );
                }
            }
            check_abort(ctl)?;
        }
        Ok(())
    }

    /// Saves each store of the run as its pipeline's version, as the mount
    /// says and the run ended, and says what became of each.
    fn save_state(
        self: &Arc<Self>,
        a: &Assignment,
        run_dir: &Path,
        exit: RunExit,
    ) -> Vec<StateResult> {
        a.state
            .iter()
            .map(|mount| {
                let dir = run_dir.join("state").join(&mount.name);
                let not_saved = |why: &str| StateOutcome::NotSaved {
                    why: why.to_owned(),
                };
                let outcome = if mount.save == StateSave::Never {
                    not_saved("manual run")
                } else if exit.killed {
                    not_saved("killed")
                } else if mount.save == StateSave::Success && exit.code != Some(0) {
                    not_saved("the job failed")
                } else if !dir.is_dir() {
                    not_saved("no directory")
                } else {
                    match self.send_state(&a.run, &mount.name, &dir) {
                        Ok(bytes) => StateOutcome::Saved { bytes },
                        Err(message) => StateOutcome::Failed { message },
                    }
                };
                eprintln!("[enlist] {}: state {}: {outcome:?}", a.run, mount.name);
                StateResult {
                    name: mount.name.clone(),
                    from: mount.version,
                    outcome,
                }
            })
            .collect()
    }

    /// Stages every input at once. Each is a transfer of its own, bound by a
    /// link or a disk and not by this thread, so they overlap. The first
    /// error, in the order of the inputs, is the run's.
    fn stage_inputs(
        self: &Arc<Self>,
        consumer: &str,
        inputs: &Path,
        needs: &[Input],
    ) -> Result<(), Prep> {
        std::thread::scope(|scope| {
            let staging: Vec<_> = needs
                .iter()
                .map(|input| {
                    std::thread::Builder::new()
                        .name("zeughaus-enlist-stage".into())
                        .spawn_scoped(scope, move || self.stage_input(consumer, inputs, input))
                })
                .collect();
            let mut first = Ok(());
            for thread in staging {
                let staged = match thread {
                    Ok(handle) => handle.join().unwrap_or_else(|_| {
                        Err(Prep::Failed("an input thread panicked".to_owned()))
                    }),
                    Err(e) => Err(Prep::Failed(format!(
                        "cannot start a thread to stage inputs: {e}"
                    ))),
                };
                if first.is_ok() {
                    first = staged;
                }
            }
            first
        })
    }

    /// Puts one need's artifacts under `inputs/<need>`, for the run
    /// `consumer`.
    fn stage_input(
        self: &Arc<Self>,
        consumer: &str,
        inputs: &Path,
        input: &Input,
    ) -> Result<(), Prep> {
        if !valid_name(&input.need) {
            return Err(Prep::Failed(format!("{:?} is not a job name", input.need)));
        }
        let dest = inputs.join(&input.need);
        match &input.source {
            InputSource::Local { run } => {
                if !safe_run(run) {
                    return Err(Prep::Failed(format!("{run:?} is not a run")));
                }
                let from = artifacts_dir(&self.state_dir).join(run);
                if from.is_dir() {
                    stage::stage_tree(&from, &dest)
                        .map_err(|e| format!("cannot stage inputs of {}: {e}", input.need))?;
                }
            }
            InputSource::Ci { run } => {
                if !safe_run(run) {
                    return Err(Prep::Failed(format!("{run:?} is not a run")));
                }
                // A set the CI had this runner fetch before the run started.
                if self.claim_prefetch(consumer, &input.need, &dest)? {
                    return Ok(());
                }
                self.fetch_input(consumer, &input.need, run, &dest)
                    .map_err(|e| format!("cannot fetch inputs of {}: {e}", input.need))?;
            }
        }
        Ok(())
    }

    /// Waits for the run to end, then keeps what it left and reports it.
    fn supervise(self: &Arc<Self>, ctl: &Arc<RunCtl>, started: Started) {
        let Started {
            handle,
            run_dir,
            started,
        } = started;
        let exit = handle.wait();
        // The exit record is what pruning keeps or deletes a run by, and
        // what a restarted runner reads; the job node writes it for its own
        // runs, so this does for the CI's.
        if let Err(e) = record_run_end(&run_dir, exit, started, None, &[]) {
            eprintln!("[enlist] {}: {e}", run_dir.display());
        }
        self.finish(ctl, &run_dir, started, exit);
    }

    /// The run is over: keep its artifacts, give back its machine and make
    /// its end known to the delivery thread.
    fn finish(self: &Arc<Self>, ctl: &Arc<RunCtl>, run_dir: &Path, started: u64, exit: RunExit) {
        let a = &ctl.assignment;
        let timed_out = exit.code == Some(124) || run_dir.join("timeout").exists();
        let source = run_dir.join("artifacts");
        let session_request = read_session_request(&source);
        let artifacts = exit.code == Some(0)
            && stage::has_entries(&source)
            && self.keep_artifacts(&a.run, &source);
        let state = self.save_state(a, run_dir, exit);
        let end = RunEnd {
            code: exit.code,
            killed: exit.killed,
            timed_out,
            artifacts,
            state,
            session_request,
        };
        if let Place::Machine { name } = &a.place
            && let Some(vm) = self.machines.get(name)
        {
            vm.release();
        }
        if !ctl.forgotten.load(Ordering::SeqCst) {
            let assigned = Assigned {
                assignment: a.clone(),
                run_dir: run_dir.to_path_buf(),
                started,
                end: Some(end.clone()),
            };
            if let Err(e) = write_json(&self.assigned_path(&a.run), &assigned) {
                eprintln!("[enlist] {}: {e}", a.run);
            }
        }
        *lock(&ctl.end) = Some(end);
        eprintln!(
            "[enlist] {}: ended ({})",
            a.run,
            match exit.code {
                Some(code) => format!("exit {code}"),
                None if exit.killed => "killed".to_owned(),
                None => "signal".to_owned(),
            }
        );
        // Given back only after this run's own sweep: the workspace it just
        // used is the warmest, and the next job of its place shares the
        // claim instead of waiting for it.
        self.housekeeping(a);
        drop(lock(&ctl.workspace).take());
        remove_inputs(&run_dir.join("inputs"));
        remove_state(&run_dir.join("state"));
    }

    /// Moves the artifacts of `run` out of its run directory to
    /// `ci/artifacts/<run>`, so the set exists once on disk. Where a rename
    /// is not possible the files are linked instead. False when the set was
    /// not kept.
    fn keep_artifacts(&self, run: &str, source: &Path) -> bool {
        let dest = artifacts_dir(&self.state_dir).join(run);
        if let Err(e) = cleanup::remove_tree(&dest) {
            eprintln!("[enlist] {run}: cannot remove a stale artifact set: {e}");
        }
        if let Some(parent) = dest.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            eprintln!("[enlist] {run}: artifacts not kept: {e}");
            return false;
        }
        let Err(e) = std::fs::rename(source, &dest) else {
            return true;
        };
        eprintln!("[enlist] {run}: cannot move the artifacts ({e}); linking them");
        match stage::link_tree(source, &dest) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[enlist] {run}: artifacts not kept: {e}");
                false
            }
        }
    }

    /// Removes the inputs and stores of every run that has ended and still
    /// has them: a process that stopped between a run's exit record and the
    /// removal left them there. A run without an exit record is still going,
    /// and its end removes them; a recovered run without an end still saves
    /// its stores, and its end removes them too.
    pub(super) fn sweep_inputs(&self) {
        let saving: HashSet<PathBuf> = lock(&self.runs)
            .values()
            .filter_map(|ctl| ctl.running_in())
            .collect();
        for run_dir in self.host.run_dirs() {
            if run_dir.join("exit").exists() {
                remove_inputs(&run_dir.join("inputs"));
                if !saving.contains(&run_dir) {
                    remove_state(&run_dir.join("state"));
                }
            }
        }
    }

    /// Disk housekeeping after a run: workspaces over budget and container
    /// images superseded or unused for two weeks. Image removal is skipped
    /// while an image build holds the images lock; the end of the next
    /// container run prunes instead.
    fn housekeeping(&self, finished: &Assignment) {
        cleanup::enforce_budget(&self.state_dir, self.config.budget_gb, &self.workspaces);
        if self.containers && matches!(finished.place, Place::Container { .. }) {
            // Serializes `images.json` between threads, so a busy lock below
            // is a build and never another housekeeping.
            let _held = lock(&self.images_lock);
            let _images =
                match cleanup::try_lock_images(&cleanup::images_lock_path(&self.state_dir)) {
                    Ok(Some(file)) => file,
                    Ok(None) => {
                        eprintln!(
                            "[enlist] {}: images not pruned while an image builds",
                            finished.run
                        );
                        return;
                    }
                    Err(e) => {
                        eprintln!("[enlist] images not pruned: {e}");
                        return;
                    }
                };
            // A run assigned since `live` was taken is in `runs` before its
            // launcher inspects or builds its image, so its tag is kept.
            let used: HashSet<String> = lock(&self.runs)
                .values()
                .filter_map(|ctl| match &ctl.assignment.place {
                    Place::Container { tag, .. } => Some(tag.clone()),
                    _ => None,
                })
                .chain(match &finished.place {
                    Place::Container { tag, .. } => Some(tag.clone()),
                    _ => None,
                })
                .collect();
            cleanup::prune_images(&used, &super::ci_dir(&self.state_dir).join("images.json"));
        }
    }

    /// Takes over the runs a previous process left: each one keeps being
    /// delivered, and one without an end is waited for through its exit
    /// record, which the mux's adoption writes when the reattached terminal
    /// ends. A run no terminal was reattached for (a Windows runner has no
    /// shims, and a shim may have died with its host) ended with the
    /// previous process and is recorded as killed.
    pub fn recover(self: &Arc<Self>) {
        let Ok(entries) = std::fs::read_dir(assigned_dir(&self.state_dir)) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let assigned: Assigned = match read_json(&path) {
                Ok(assigned) => assigned,
                Err(e) => {
                    eprintln!("[enlist] {e}");
                    continue;
                }
            };
            let Assigned {
                assignment,
                run_dir,
                started,
                end,
            } = assigned;
            let run = assignment.run.clone();
            let ended = end.is_some();
            let ctl = Arc::new(RunCtl::new(assignment));
            *lock(&ctl.live) = Some(run_dir.clone());
            if end.is_none() {
                let workspace = work_dir(
                    &self.state_dir,
                    &ctl.assignment.repo,
                    &ctl.assignment.place.workspace(),
                );
                *lock(&ctl.workspace) = Some(self.workspaces.for_run(workspace));
            }
            *lock(&ctl.end) = end;
            lock(&self.runs).insert(run.clone(), Arc::clone(&ctl));
            eprintln!(
                "[enlist] {run}: recovered ({})",
                if ended { "ended" } else { "running" }
            );
            self.deliver_log(&ctl, &run_dir);
            if ended {
                continue;
            }
            if let Place::Machine { name } = &ctl.assignment.place
                && let Some(vm) = self.machines.get(name)
            {
                vm.adopt();
            }
            if read_run_end(&run_dir).is_none() && !self.host.has_run(&run_dir) {
                let exit = RunExit {
                    code: None,
                    killed: true,
                };
                if let Err(e) = record_run_end(&run_dir, exit, started, None, &[]) {
                    eprintln!("[enlist] {run}: {e}");
                }
            }
            let exec = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name("zeughaus-enlist-watch".into())
                .spawn(move || {
                    let exit = loop {
                        if let Some(exit) = read_run_end(&run_dir) {
                            break exit;
                        }
                        std::thread::sleep(RECOVERY_POLL);
                    };
                    exec.finish(&ctl, &run_dir, started, exit);
                });
            if let Err(e) = spawned {
                eprintln!("[enlist] {run}: cannot watch a recovered run: {e}");
            }
        }
    }

    /// Starts the thread that delivers `run`'s log and, once it is over,
    /// its end.
    ///
    /// It follows the connection: each new one starts from the offset the
    /// CI's welcome reports, so a loss costs a resend of what was in flight
    /// and nothing else. It ends when the CI forgets the run.
    fn deliver_log(self: &Arc<Self>, ctl: &Arc<RunCtl>, run_dir: &Path) {
        let exec = Arc::clone(self);
        let run_name = ctl.assignment.run.clone();
        let ctl = Arc::clone(ctl);
        let wal = run_dir.join("wal");
        let spawned = std::thread::Builder::new()
            .name("zeughaus-enlist-log".into())
            .spawn(move || {
                let run = ctl.assignment.run.clone();
                // A run with secrets is delivered through a masker, which
                // reads the file from its start after every new connection.
                let masks = ctl.masks.get().filter(|masks| !masks.is_empty()).cloned();
                let mut masked = masks.as_deref().map(Masked::new);
                let mut generation = 0u64;
                let mut sent = 0u64;
                let mut idle = 0u32;
                let mut finished = false;
                let mut was_ended = false;
                while !ctl.forgotten.load(Ordering::SeqCst) {
                    std::thread::sleep(LOG_POLL);
                    let Some((current, tx, offset)) = exec.link_of(&run) else {
                        continue;
                    };
                    if current != generation {
                        generation = current;
                        sent = offset;
                        idle = 0;
                        finished = false;
                        if let Some(masks) = &masks {
                            masked = Some(Masked::new(masks));
                        }
                    }
                    let end = lock(&ctl.end).clone();
                    if end.is_some() && !was_ended {
                        was_ended = true;
                        idle = 0;
                    }
                    let pumped = match &mut masked {
                        Some(masked) => pump_masked(&wal, &run, &tx, masked, &mut sent),
                        None => pump(&wal, &run, &tx, &mut sent),
                    };
                    match pumped {
                        Ok(0) => idle += 1,
                        Ok(_) => idle = 0,
                        // The connection went away under the send; the next
                        // turn finds the new one, or none.
                        Err(Pump::Closed) => {
                            generation = 0;
                            continue;
                        }
                        Err(Pump::Read(e)) => {
                            eprintln!("[enlist] {run}: cannot read the log: {e}");
                            continue;
                        }
                    }
                    let Some(end) = end else {
                        continue;
                    };
                    if idle < SETTLE_PASSES || finished {
                        continue;
                    }
                    // What the masker still holds goes before the end.
                    if let Some(masked) = &mut masked {
                        let rest = masked.masker.flush();
                        if send_released(&run, &tx, masked, rest, &mut sent).is_err() {
                            generation = 0;
                            continue;
                        }
                    }
                    if tx
                        .blocking_send(FromRunner::Finished {
                            run: run.clone(),
                            end,
                        })
                        .is_ok()
                    {
                        finished = true;
                    }
                }
            });
        if let Err(e) = spawned {
            eprintln!("[enlist] {run_name}: cannot start the log thread: {e}");
        }
    }
}

/// Why a delivery pass stopped.
enum Pump {
    /// The connection's queue is gone.
    Closed,
    Read(std::io::Error),
}

/// Sends the log from `*sent` to its end in chunks. Returns the bytes sent.
/// A log that does not exist yet has nothing to send.
fn pump(
    wal: &Path,
    run: &str,
    tx: &tokio::sync::mpsc::Sender<FromRunner>,
    sent: &mut u64,
) -> Result<u64, Pump> {
    let mut file = match std::fs::File::open(wal) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Pump::Read(e)),
    };
    file.seek(SeekFrom::Start(*sent)).map_err(Pump::Read)?;
    let mut total = 0;
    let mut buf = vec![0u8; MAX_OUTPUT_CHUNK];
    loop {
        let n = file.read(&mut buf).map_err(Pump::Read)?;
        if n == 0 {
            return Ok(total);
        }
        let message = FromRunner::Output {
            run: run.to_owned(),
            offset: *sent,
            bytes: buf[..n].to_vec(),
        };
        if tx.blocking_send(message).is_err() {
            return Err(Pump::Closed);
        }
        *sent += n as u64;
        total += n as u64;
    }
}

/// A run's log as the CI gets it when the run has secrets: the file read
/// from its start through a [`Masker`], which keeps every offset.
struct Masked {
    masker: Masker,
    /// File bytes fed into the masker.
    fed: u64,
    /// Masked bytes released so far: the log offset of the next one.
    released: u64,
}

impl Masked {
    fn new(masks: &[Vec<u8>]) -> Masked {
        Masked {
            masker: Masker::new(masks.to_vec()),
            fed: 0,
            released: 0,
        }
    }
}

/// Feeds what the log grew by into the masker and sends what it releases,
/// from `*sent` on. Returns the bytes the log grew by: a pass that only
/// releases held bytes is not growth.
fn pump_masked(
    wal: &Path,
    run: &str,
    tx: &tokio::sync::mpsc::Sender<FromRunner>,
    masked: &mut Masked,
    sent: &mut u64,
) -> Result<u64, Pump> {
    let mut file = match std::fs::File::open(wal) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Pump::Read(e)),
    };
    file.seek(SeekFrom::Start(masked.fed)).map_err(Pump::Read)?;
    let mut total = 0;
    let mut buf = vec![0u8; MAX_OUTPUT_CHUNK];
    loop {
        let n = file.read(&mut buf).map_err(Pump::Read)?;
        if n == 0 {
            return Ok(total);
        }
        masked.masker.feed(&buf[..n]);
        masked.fed += n as u64;
        total += n as u64;
        let ready = masked.masker.take_ready();
        send_released(run, tx, masked, ready, sent)?;
    }
}

/// Sends the masked `bytes` the masker just released, skipping what the CI
/// already holds (`*sent` is past them after a reconnect).
fn send_released(
    run: &str,
    tx: &tokio::sync::mpsc::Sender<FromRunner>,
    masked: &mut Masked,
    bytes: Vec<u8>,
    sent: &mut u64,
) -> Result<(), Pump> {
    let from = masked.released;
    masked.released += bytes.len() as u64;
    let skip = sent.saturating_sub(from).min(bytes.len() as u64) as usize;
    for chunk in bytes[skip..].chunks(MAX_OUTPUT_CHUNK) {
        let message = FromRunner::Output {
            run: run.to_owned(),
            offset: *sent,
            bytes: chunk.to_vec(),
        };
        if tx.blocking_send(message).is_err() {
            return Err(Pump::Closed);
        }
        *sent += chunk.len() as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use zeughaus_link::enlist::{Checkout, UploadDir};

    use super::*;

    /// A job as the CI gives it to a runner of this host's kind: a Windows
    /// runner runs `.ps1` jobs only.
    fn assignment() -> Assignment {
        let (file, interpreter) = if cfg!(windows) {
            ("build.ps1", "powershell")
        } else {
            ("build.sh", "/bin/sh")
        };
        Assignment {
            run: "demo.7.build".to_owned(),
            repo: "demo".to_owned(),
            number: 7,
            job: "build".to_owned(),
            url: String::new(),
            fetch_user: String::new(),
            fetch_token: None,
            sha: "ab12".to_owned(),
            file: file.to_owned(),
            interpreter: interpreter.to_owned(),
            place: Place::Host,
            env: Vec::new(),
            handoff: None,
            timeout_minutes: 1,
            inputs: Vec::new(),
            checkout: Checkout::Clean,
            upload: None,
            state: Vec::new(),
            upstream_results: None,
        }
    }

    fn container(image: &str) -> Place {
        Place::Container {
            image: image.to_owned(),
            tag: format!("localhost/zci-demo-{image}:0123456789abcdef"),
        }
    }

    #[test]
    fn an_assignment_is_checked_before_its_names_become_paths() {
        let ok = assignment();
        assert!(validate(&ok).is_ok());
        for bad in [
            Assignment {
                repo: "../x".to_owned(),
                ..ok.clone()
            },
            Assignment {
                run: "demo.8.build".to_owned(),
                ..ok.clone()
            },
            Assignment {
                file: "../build.sh".to_owned(),
                ..ok.clone()
            },
            Assignment {
                sha: "main".to_owned(),
                ..ok.clone()
            },
            // The workspace is named after the place, so its image or
            // machine name is a path component.
            Assignment {
                place: container("../x"),
                ..ok.clone()
            },
            Assignment {
                place: Place::Machine {
                    name: "x/y".to_owned(),
                },
                ..ok.clone()
            },
        ] {
            assert!(validate(&bad).is_err(), "{bad:?}");
        }
        // A Windows runner has no containers.
        let in_container = Assignment {
            place: container("trixie"),
            ..ok
        };
        assert_eq!(validate(&in_container).is_ok(), cfg!(unix));
    }

    /// The names of a manual run's checkouts become directories below its
    /// workspace and their commits arguments of git: nothing of them is used
    /// before it is checked.
    #[test]
    fn a_manual_run_is_checked_before_its_trees_become_paths() {
        let dir = |name: &str, sha: &str| UploadDir {
            dir: name.to_owned(),
            sha: sha.to_owned(),
        };
        let ok = Assignment {
            run: "demo.9.check".to_owned(),
            number: 9,
            job: "check".to_owned(),
            sha: "a".repeat(40),
            upload: Some(Upload {
                dirs: vec![dir("demo", &"a".repeat(40)), dir("weida", &"b".repeat(40))],
            }),
            ..assignment()
        };
        assert!(validate(&ok).is_ok());
        let in_container = Assignment {
            place: container("trixie"),
            ..ok.clone()
        };
        assert_eq!(validate(&in_container).is_ok(), cfg!(unix));

        let with = |dirs: Vec<UploadDir>| Assignment {
            upload: Some(Upload { dirs }),
            ..ok.clone()
        };
        for bad in [
            with(Vec::new()),
            with(
                (0..=MAX_MANUAL_DIRS)
                    .map(|i| dir(&format!("d{i}"), "ab12"))
                    .collect(),
            ),
            with(vec![dir("../weida", "ab12")]),
            with(vec![dir("a/b", "ab12")]),
            with(vec![dir("demo", "main")]),
            with(vec![dir("demo", "")]),
            // A machine's workspace is one bundle, copied into the guest.
            Assignment {
                place: Place::Machine {
                    name: "win11".to_owned(),
                },
                ..ok.clone()
            },
        ] {
            assert!(validate(&bad).is_err(), "{bad:?}");
        }
    }

    /// `CI_SIBLINGS` is a directory of the workspace, as the job sees the
    /// workspace: the host's path, or `/work` in a container.
    #[test]
    fn the_siblings_are_a_directory_of_the_workspace() {
        let workspace = Path::new("work").join("demo").join("host");
        assert_eq!(
            Path::new(&siblings_var(&Place::Host, &workspace)),
            workspace.join(".zci-siblings")
        );
        assert_eq!(
            siblings_var(&container("trixie"), &workspace),
            "/work/.zci-siblings"
        );
    }

    /// `CI_STATE` is the run's `state/` where the job sees the run directory.
    #[test]
    fn the_stores_are_a_directory_of_the_run() {
        let run_dir = Path::new("runs").join("7");
        assert_eq!(
            Path::new(&state_var(&Place::Host, &run_dir)),
            run_dir.join("state")
        );
        assert_eq!(state_var(&container("trixie"), &run_dir), "/ci/run/state");
    }

    /// `CI_UPSTREAM_RESULTS` names the file in the run directory where the
    /// job sees it; a machine's file travels in `vm/` to the guest's run.
    #[test]
    fn upstream_results_are_in_the_run_directory_as_the_job_sees_it() {
        let run_dir = Path::new("/s/runs/4");
        let run = "demo.7.build";
        // Joined, so a Windows host's separator is the one the var shows.
        let file = run_dir.join("upstream-results.json");
        assert_eq!(
            upstream_results_path(&Place::Host, run_dir, run),
            (file.clone(), file.to_string_lossy().into_owned())
        );
        assert_eq!(
            upstream_results_path(&container("trixie"), run_dir, run),
            (file.clone(), "/ci/run/upstream-results.json".to_owned())
        );
        assert_eq!(
            upstream_results_path(
                &Place::Machine {
                    name: "win11".to_owned()
                },
                run_dir,
                run
            ),
            (
                Path::new("/s/runs/4/vm/upstream-results.json").to_path_buf(),
                r"W:\ci\runs\demo.7.build\upstream-results.json".to_owned()
            )
        );
    }

    #[test]
    fn the_names_of_the_stores_are_checked_before_they_become_paths() {
        use zeughaus_link::enlist::StateMount;
        let mount = |name: &str| StateMount {
            name: name.to_owned(),
            version: Some(3),
            save: StateSave::Success,
        };
        let with = |state: Vec<StateMount>| Assignment {
            state,
            ..assignment()
        };
        assert!(validate(&with(vec![mount("corpus"), mount("seen")])).is_ok());
        assert_eq!(
            validate(&with(vec![mount("../x")])),
            Err("\"../x\" is not a state name".to_owned())
        );
        let nine = (0..9).map(|i| mount(&format!("s{i}"))).collect();
        assert_eq!(validate(&with(nine)), Err("more than 8 states".to_owned()));
        let on_machine = Assignment {
            place: Place::Machine {
                name: "win11".to_owned(),
            },
            interpreter: "powershell".to_owned(),
            file: "build.ps1".to_owned(),
            ..with(vec![mount("corpus")])
        };
        let refused = validate(&on_machine).unwrap_err();
        assert!(
            cfg!(windows) || refused == "state is kept on a runner's host or in a container",
            "{refused}"
        );
    }

    /// Tests that touch the filesystem, network, processes or real time: the
    /// integration tier (`.config/nextest.toml`).
    mod io {
        use super::*;

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("zci-run-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// The log goes out from the offset it is asked to start at, in pieces
        /// that join back to the file, and a second pass sends only what grew.
        #[test]
        fn the_log_is_sent_from_an_offset_and_only_what_grew() {
            let dir = scratch("pump");
            let wal = dir.join("wal");
            std::fs::write(&wal, b"hello world").unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let mut sent = 6;
            assert_eq!(pump(&wal, "r", &tx, &mut sent).ok(), Some(5));
            assert_eq!(pump(&wal, "r", &tx, &mut sent).ok(), Some(0));
            {
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&wal)
                    .unwrap()
                    .write_all(b"!!")
                    .unwrap();
            }
            assert_eq!(pump(&wal, "r", &tx, &mut sent).ok(), Some(2));
            let mut got = Vec::new();
            while let Ok(FromRunner::Output { offset, bytes, .. }) = rx.try_recv() {
                assert_eq!(offset, 6 + got.len() as u64);
                got.extend(bytes);
            }
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(got, b"world!!");
        }

        #[test]
        fn a_log_that_does_not_exist_yet_has_nothing_to_send() {
            let (tx, _rx) = tokio::sync::mpsc::channel(1);
            let mut sent = 0;
            assert_eq!(
                pump(Path::new("/nonexistent/wal"), "r", &tx, &mut sent).ok(),
                Some(0)
            );
        }

        #[test]
        fn a_session_request_is_read_only_from_a_small_regular_utf8_file() {
            let dir = scratch("session-request");
            let file = dir.join(SESSION_REQUEST_FILE);
            assert_eq!(read_session_request(&dir), None);
            assert_eq!(read_session_request(&dir.join("missing")), None);

            std::fs::write(&file, "# T\n").unwrap();
            assert_eq!(
                read_session_request(&dir),
                Some(SessionRequest::Body("# T\n".to_owned()))
            );
            std::fs::remove_file(&file).unwrap();

            #[cfg(unix)]
            {
                let target = dir.join("target.md");
                std::fs::write(&target, "# secret\n").unwrap();
                std::os::unix::fs::symlink(&target, &file).unwrap();
                assert_eq!(
                    read_session_request(&dir),
                    Some(SessionRequest::Refused(
                        "agent-session.md is not a regular file".to_owned()
                    ))
                );
                std::fs::remove_file(&file).unwrap();
            }

            std::fs::write(&file, vec![b'x'; MAX_SESSION_REQUEST_BYTES + 1]).unwrap();
            assert_eq!(
                read_session_request(&dir),
                Some(SessionRequest::Refused(format!(
                    "agent-session.md is {} bytes, at most {MAX_SESSION_REQUEST_BYTES}",
                    MAX_SESSION_REQUEST_BYTES + 1
                )))
            );

            std::fs::write(&file, [0xff]).unwrap();
            let refused = read_session_request(&dir);
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(
                refused,
                Some(SessionRequest::Refused(
                    "agent-session.md is not UTF-8".to_owned()
                ))
            );
        }
    }
}

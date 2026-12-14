//! The agent sessions a worker opens in a terminal, and the work shell of a
//! project:
//!
//! - `zh session plan <repo> [--ticket <n> [--resume <file>]]`: omp in plan
//!   mode in the plan clone, a checkout detached at the repository's default
//!   branch that this keeps clean and current. It borrows the master
//!   clone's objects and never builds. With a ticket, omp starts planning
//!   that ticket of the CI at once; after a Refine it resumes the omp
//!   session that wrote the ticket's plan with the user's review attached.
//! - `zh session master <repo> --ticket <n>`: omp executing the plan of
//!   ticket `n`, which the CI put in progress on this runner, in the master
//!   clone. A clean clone is fast-forwarded to the default branch first; the
//!   ticket's earlier omp session is resumed whenever there is one, and
//!   after every exit of omp while the ticket is still in progress. A clone
//!   that holds work of another ticket, or work no master recorded, refuses
//!   the session.
//! - `zh session work <host/owner/name> [--branch <branch>]`: the user's
//!   shell in the work checkout of a project, which is cloned first when it
//!   is missing.
//!
//! Their progress goes to stderr: stdout is the terminal omp draws in.
//!
//! Both clones live in the worker's state directory, never among the user's
//! own checkouts ([`zeughaus_link::agents`]). A missing one is cloned over
//! ssh from the origin in the session's terminal before the session starts.
//! While a session runs it holds a shared lock on the clone's
//! `.git/zeughaus-session.lock`, so `tidy` leaves the clone alone.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use zeughaus_link::agents::{
    Holds, MASTER_RECORD, Start, git, master_dir, master_sessions, master_start, plan_clone_dir,
};
#[cfg(unix)]
use zeughaus_link::agents::{checkout_of, work_root};
use zeughaus_link::files::write_atomic;
use zeughaus_link::{CiReply, CiRequest, DocKind, DocState, DocView};

use crate::ci::client::{Client, Link};
use crate::exit::Failure;

/// The file in a clone's git directory a session holds a shared lock on
/// while it runs, and `tidy` an exclusive one while it works on the clone.
pub const SESSION_LOCK: &str = "zeughaus-session.lock";

/// An omp that ends within `QUICK_OMP` of its start `MAX_QUICK` times in a
/// row ends the master.
const QUICK_OMP: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_QUICK: u32 = 3;

/// The ssh URL `origin` (`host/owner/name`, as `checkout_of` accepts it) is
/// cloned from: scp form, or an `ssh://` URL when the host names a port.
fn clone_url(origin: &str) -> String {
    let (host, rest) = origin.split_once('/').unwrap_or((origin, ""));
    if host.contains(':') {
        format!("ssh://git@{host}/{rest}.git")
    } else {
        format!("git@{host}:{rest}.git")
    }
}

/// Whether `value` is an omp session id rather than a session file: omp
/// finds a session by id prefix in its session directory.
pub fn is_session_id(value: &Path) -> bool {
    value.to_str().is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

/// The omp the sessions run: `$ZEUGHAUS_OMP`, else `omp` on the PATH.
fn omp_program() -> std::ffi::OsString {
    std::env::var_os("ZEUGHAUS_OMP")
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| "omp".into())
}

/// What the master tells omp to do with its ticket's plan; `machines` is
/// whether `ZEUGHAUS_MACHINES` names other hosts, `filed` the tickets the
/// plan's sections became, which the attached plan leaves out.
fn instruction(
    repo: &str,
    number: u64,
    branch: &str,
    machines: bool,
    filed: &[zeughaus_link::FiledTicket],
) -> String {
    let mut text = format!(
        "Execute the plan of the attached approved zeughaus ticket #{number} of {repo} from \
         top to bottom. When its work is complete (gate passed, committed and pushed as \
         AGENTS.md describes), write your final report (what was done, the verification run \
         with its figures, every target of the plan met or missed, anything left open or \
         deviating from the plan), call the zeughaus tool plan_done with repo {repo}, \
         number {number} and that report as report, and end the session with the same text. \
         Other plans of this repository may be executing on other runners at the same time: \
         fetch and rebase onto origin/{branch} right before every push."
    );
    if machines {
        text.push_str(
            " This session has the machines in ZEUGHAUS_MACHINES (name=ssh destination) for \
             work on other hosts.",
        );
    }
    if !filed.is_empty() {
        let tickets: Vec<String> = filed
            .iter()
            .map(|ticket| {
                let reference = if ticket.repo == repo {
                    format!("#{}", ticket.number)
                } else {
                    format!("#{}-{}", ticket.repo, ticket.number)
                };
                format!("{reference} ({})", ticket.title)
            })
            .collect();
        text.push_str(&format!(
            " Its sections for other tickets were filed as tickets of their own and are left \
             out of the attached plan: {}.",
            tickets.join(", ")
        ));
    }
    text
}

/// What a master tells the omp session of its ticket it resumes, with
/// `holds` what the clone keeps of it.
fn resume_instruction(repo: &str, number: u64, branch: &str, holds: Holds) -> String {
    format!(
        "This omp session executes zeughaus ticket #{number} of {repo} and was interrupted; the \
         master clone keeps what it had ({}). Look at git status and git log \
         origin/{branch}..HEAD, then go on with the plan where it stopped. Fetch and rebase onto \
         origin/{branch} right before every push, and once its work is complete write your \
         final report (what was done, the verification run with its figures, every target of \
         the plan met or missed, anything left open or deviating from the plan), call the \
         zeughaus tool plan_done with repo {repo}, number {number} and that report as \
         report, and end the session with the same text.",
        holds.text()
    )
}

/// What `plan` tells omp to do with an attached ticket.
fn ticket_instruction(repo: &str, number: u64, source: &str) -> String {
    format!(
        "Make a plan for the attached zeughaus ticket #{number} of {repo}, written by {source}. \
         It is a request: check it against this repository before planning. When the plan is \
         complete, submit it with the submit_plan tool: zeughaus stores it on the ticket for \
         the user's review, and this session ends."
    )
}

/// What a resumed plan session is told with the user's review attached.
fn refine_instruction(repo: &str, number: u64) -> String {
    format!(
        "The user reviewed your plan for zeughaus ticket #{number} of {repo}; the review is \
         attached. Revise the plan file: drop every section it deletes, act on every \
         annotation, then submit it again with submit_plan."
    )
}

/// What a plan session is told that revises a plan it cannot resume.
fn replan_instruction(repo: &str, number: u64) -> String {
    format!(
        "The attached plan for zeughaus ticket #{number} of {repo} was reviewed by the user; \
         the ticket, the plan and the review are attached. Write the revised plan to \
         local://<slug>-plan.md and submit it with submit_plan."
    )
}

/// The ticket a plan session is given: its title, what it asks for, its
/// links both ways, each with the linked ticket's title and state when
/// `docs` (its repository's tickets) has it, and its comments.
fn ticket_brief(doc: &DocView, docs: &[DocView], now: u64) -> String {
    use zeughaus_link::LinkKind;
    let mut text = format!("# #{} {}\n\n", doc.number, doc.title);
    let proposal = zeughaus_link::text_without_title(&doc.body);
    if proposal.trim().is_empty() {
        text.push_str("(no proposal text: this ticket started as a plan)\n");
    } else {
        text.push_str(proposal.trim_end());
        text.push('\n');
    }
    let line = |verb: &str, reference: String, same: Option<u64>| match same
        .and_then(|number| docs.iter().find(|d| d.number == number))
    {
        Some(other) => format!(
            "- {verb} {reference} {} ({})\n",
            other.title,
            other.state.name()
        ),
        None => format!("- {verb} {reference}\n"),
    };
    let mut links = String::new();
    for link in &doc.links {
        let verb = match link.kind {
            LinkKind::DependsOn => "depends on",
            LinkKind::Related => "related to",
        };
        let same = link.repo.is_none().then_some(link.number);
        links.push_str(&line(verb, link.reference(&doc.repo), same));
    }
    for (kind, number) in zeughaus_link::linked_from(doc.number, docs) {
        let verb = match kind {
            LinkKind::DependsOn => "blocks",
            LinkKind::Related => "related to",
        };
        links.push_str(&line(verb, format!("#{number}"), Some(number)));
    }
    if !links.is_empty() {
        text.push_str("\n## Links\n\n");
        text.push_str(&links);
    }
    if !doc.comments.is_empty() {
        text.push('\n');
        text.push_str(&crate::ci::docs::comments_text(&doc.comments, now));
    }
    text
}

/// What a resumed Refine is given: the review, then the ticket's comments.
fn refine_text(doc: &DocView, now: u64) -> String {
    let mut text = doc.feedback.clone();
    if !doc.comments.is_empty() {
        text.push_str("\n\n");
        text.push_str(&crate::ci::docs::comments_text(&doc.comments, now));
    }
    text
}

/// Clones `origin` into `dir` when it is missing and checks `branch`
/// out: the branch itself in the master clone (no `reference`), or
/// `origin/<branch>` detached in the plan clone, which borrows the
/// objects of the `reference` clone.
fn ensure_clone(
    dir: &Path,
    origin: &str,
    branch: &str,
    reference: Option<&Path>,
) -> Result<(), String> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(format!("{} exists and is no checkout", dir.display()));
        }
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let url = clone_url(origin);
    eprintln!("cloning {url} into {}", dir.display());
    // Inherited stdio: the progress and an ssh prompt belong in the
    // session's terminal.
    let mut command = Command::new("git");
    command.arg("clone");
    if let Some(reference) = reference {
        command.arg("--reference").arg(reference);
    }
    let status = command
        .arg("--no-checkout")
        .arg(&url)
        .arg(dir)
        .status()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !status.success() {
        return Err(format!("git clone {url} failed ({status})"));
    }
    let tracking = format!("origin/{branch}");
    match reference {
        None => git(dir, &["checkout", "-q", branch])?,
        Some(_) => git(dir, &["checkout", "-q", "--detach", &tracking])?,
    };
    Ok(())
}

/// A shared lock on the clone's session lock file, held as long as the
/// returned file lives. It only waits while `tidy` holds the file.
fn session_lock(dir: &Path) -> Result<std::fs::File, String> {
    let path = dir.join(".git").join(SESSION_LOCK);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    file.lock_shared()
        .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(file)
}

/// On Windows nothing ends a process's children with it: closing the
/// session's tab ends this process, and the job then ends omp and
/// everything it started.
#[cfg(windows)]
fn own_tree() -> Option<crate::winjob::Job> {
    match crate::winjob::Job::kill_on_close().and_then(|job| job.assign_self().map(|()| job)) {
        Ok(job) => Some(job),
        Err(e) => {
            eprintln!("omp will outlive a closed tab: {e}");
            None
        }
    }
}

/// `zh session plan <repo> --branch <b> --origin <o> [--ticket <n>
/// [--resume <file>]]`: brings the plan clone to the default branch and
/// runs omp in plan mode there, planning ticket `n` of the CI when one is
/// named, and resuming the omp session `file` with the user's review
/// after a Refine. It holds the clone's session lock until omp ends and
/// exits with omp's code.
pub fn plan(
    state_dir: &Path,
    repo: &str,
    branch: &str,
    origin: &str,
    ticket: Option<u64>,
    resume: Option<PathBuf>,
) -> Result<ExitCode, Failure> {
    #[cfg(windows)]
    let _tree = own_tree();
    let ticket = match ticket {
        Some(n) => Some(fetch_ticket(repo, n, state_dir)?),
        None => None,
    };
    let master = master_dir(state_dir, origin)?;
    let dir = plan_clone_dir(state_dir, origin)?;
    ensure_clone(&master, origin, branch, None)?;
    let tracking = format!("origin/{branch}");
    match git(&master, &["fetch", "-q", "origin", branch]) {
        Ok(_) => eprintln!("fetched {tracking}"),
        Err(e) => eprintln!("fetch failed: {e}; using the last fetched {tracking}"),
    }
    let mut cloned_again = false;
    loop {
        ensure_clone(&dir, origin, branch, Some(&master))?;
        let status = git(&dir, &["status", "--porcelain"])?;
        if !status.trim().is_empty() {
            eprintln!("{} has changes; planning on it as it is", dir.display());
            break;
        }
        let brought = git(&dir, &["fetch", "-q", "origin", branch])
            .and_then(|_| git(&dir, &["checkout", "-q", "--detach", &tracking]));
        match brought {
            Ok(_) => {
                eprintln!("{} at {tracking}", dir.display());
                break;
            }
            // A clean clone holds nothing of value: make it anew once.
            Err(e) if !cloned_again => {
                eprintln!("{} was unusable ({e}); cloning it again", dir.display());
                std::fs::remove_dir_all(&dir)
                    .map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
                cloned_again = true;
            }
            Err(e) => return Err(Failure::from(e)),
        }
    }
    let _lock = session_lock(&dir)?;
    let mut command = Command::new(omp_program());
    command
        .arg("--model")
        .arg("@plan")
        .env("ZEUGHAUS_PLAN_SESSION", repo)
        .env("ZEUGHAUS_STATE_DIR", state_dir)
        .current_dir(&dir);
    if let Some((doc, docs)) = &ticket {
        let n = doc.number;
        let agents = state_dir.join("agents").join(repo);
        let write = |name: String, text: &str| {
            let file = agents.join(name);
            write_atomic(&file, text.as_bytes()).map(|()| file)
        };
        let at = |file: &Path| format!("@{}", file.display());
        let resumable = resume.filter(|file| {
            let there = file.is_file() || is_session_id(file);
            if !there {
                eprintln!(
                    "{} is gone; planning anew with the plan and its review attached",
                    file.display()
                );
            }
            there
        });
        let now = crate::now_secs();
        match resumable {
            Some(session) => {
                let refine = write(format!("refine-{n}.md"), &refine_text(doc, now))?;
                command
                    .arg("--resume")
                    .arg(session)
                    .arg(at(&refine))
                    .arg(refine_instruction(repo, n));
            }
            None if !doc.feedback.is_empty() => {
                let brief = write(format!("ticket-{n}.md"), &ticket_brief(doc, docs, now))?;
                let plan = write(format!("plan-{n}.md"), &doc.plan_text)?;
                // The brief carries the comments here.
                let refine = write(format!("refine-{n}.md"), &doc.feedback)?;
                command
                    .arg(at(&brief))
                    .arg(at(&plan))
                    .arg(at(&refine))
                    .arg(replan_instruction(repo, n));
            }
            None => {
                let brief = write(format!("ticket-{n}.md"), &ticket_brief(doc, docs, now))?;
                command
                    .arg(at(&brief))
                    .arg(ticket_instruction(repo, n, &doc.source));
            }
        }
        command.env("ZEUGHAUS_TICKET", n.to_string());
    }
    match command.status() {
        Ok(status) => Ok(status
            .code()
            .map_or(ExitCode::FAILURE, |code| ExitCode::from(code as u8))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(Failure::failed("omp not found on PATH"))
        }
        Err(e) => Err(Failure::failed(format!("cannot start omp: {e}"))),
    }
}

/// Ticket `number` of `repo` from the CI with its texts, refused unless
/// it is one, and the repository's tickets for the brief's links (none
/// when the list cannot be had).
fn fetch_ticket(
    repo: &str,
    number: u64,
    state_dir: &Path,
) -> Result<(DocView, Vec<DocView>), Failure> {
    let doc = fetch_doc(repo, number, state_dir)?;
    if doc.kind != DocKind::Ticket {
        return Err(Failure::not_found(format!(
            "#{number} of {repo} is no ticket"
        )));
    }
    if doc.state != DocState::Planning {
        eprintln!(
            "ticket #{number} is {}; planning it anyway",
            doc.state.name()
        );
    }
    let docs = match ask_ci(
        CiRequest::Docs {
            repo: repo.to_owned(),
        },
        state_dir,
    ) {
        Ok(CiReply::Docs { docs }) => docs,
        _ => Vec::new(),
    };
    Ok((doc, docs))
}

/// Document `number` of `repo` from the CI, with its texts.
fn fetch_doc(repo: &str, number: u64, state_dir: &Path) -> Result<DocView, Failure> {
    let request = CiRequest::Doc {
        repo: repo.to_owned(),
        number,
    };
    match ask_ci(request, state_dir)? {
        CiReply::Doc { doc: Some(doc) } => Ok(*doc),
        CiReply::Doc { doc: None } => Err(Failure::not_found(format!(
            "no document #{number} in {repo}"
        ))),
        other => Err(crate::ci::unexpected(&other)),
    }
}

/// One request to the CI this state directory dials.
fn ask_ci(request: CiRequest, state_dir: &Path) -> Result<CiReply, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Failure::failed(format!("cannot start the async runtime: {e}")))?;
    let client = Client::new(Link::resolve(None, state_dir));
    runtime.block_on(async {
        let asked = client.ci(request).await;
        client.shutdown().await;
        asked
    })
}

/// `zh session master <repo> --ticket <n> --branch <b> --origin <o>` in
/// the master clone: runs omp on the plan of ticket `n`, which the CI put
/// in progress on this runner, until the ticket is no longer in progress,
/// resuming the ticket's omp session after each exit. It exits at once
/// when the clone holds work it cannot resume.
pub fn master(
    state_dir: &Path,
    repo: &str,
    number: u64,
    branch: &str,
    origin: &str,
) -> Result<ExitCode, Failure> {
    #[cfg(windows)]
    let _tree = own_tree();
    let cwd = master_dir(state_dir, origin)?;
    ensure_clone(&cwd, origin, branch, None)?;
    std::env::set_current_dir(&cwd).map_err(|e| format!("cannot enter {}: {e}", cwd.display()))?;
    let _lock = session_lock(&cwd)?;
    let sessions = master_sessions(state_dir, repo, number);
    let mut quick = 0;
    loop {
        let plan = fetch_doc(repo, number, state_dir)?;
        if plan.kind != DocKind::Ticket || plan.state != DocState::InProgress {
            eprintln!("ticket #{number} is {}; nothing to do", plan.state.name());
            return Ok(ExitCode::SUCCESS);
        }
        let (start, holds) = master_start(&cwd, branch, number, &sessions)?;
        if holds.is_empty() {
            fast_forward(&cwd, branch)?;
        }
        record_ticket(&cwd, number)?;
        let launch = match &start {
            Start::Fresh => Launch::Fresh,
            Start::Resume(file) => Launch::Resume(file, holds),
            Start::Refuse(_) => unreachable!("master_start answers a refusal as Err"),
        };
        let started = std::time::Instant::now();
        let status = run_omp(&plan, &cwd, branch, state_dir, &sessions, launch)?;
        eprintln!("omp ended ({status})");
        quick = if started.elapsed() < QUICK_OMP {
            quick + 1
        } else {
            0
        };
        if quick >= MAX_QUICK {
            return Err(Failure::failed(format!(
                "omp ended {MAX_QUICK} times within a minute of its start; the ticket stays \
                 in progress"
            )));
        }
    }
}

/// Records ticket `number` as the one whose master runs omp in the clone.
fn record_ticket(root: &Path, number: u64) -> Result<(), String> {
    write_atomic(
        &root.join(".git").join(MASTER_RECORD),
        format!("{number}\n").as_bytes(),
    )
}

/// Puts a master clone that holds nothing on `branch` at
/// `origin/<branch>`, so a plan starts on the current default branch.
fn fast_forward(root: &Path, branch: &str) -> Result<(), String> {
    let tracking = format!("origin/{branch}");
    if let Err(e) = git(root, &["fetch", "-q", "--prune", "origin", branch]) {
        eprintln!("fetch failed: {e}; using the last fetched {tracking}");
    }
    let head = git(root, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
    if head.trim() != format!("refs/heads/{branch}") {
        git(root, &["checkout", "-q", branch])?;
    }
    let range = format!("HEAD..{tracking}");
    let counted = git(root, &["rev-list", "--count", &range])?;
    let behind: u64 = counted
        .trim()
        .parse()
        .map_err(|_| format!("git rev-list --count {range} answered {counted:?}"))?;
    if behind > 0 {
        git(root, &["merge", "--ff-only", "-q", &tracking])?;
        eprintln!("fast-forwarded {behind} commits");
    }
    Ok(())
}

/// How `run_omp` starts omp: on the plan, or resuming the ticket's
/// session file in a clone that holds `Holds`.
enum Launch<'a> {
    Fresh,
    Resume(&'a Path, Holds),
}

/// Runs omp on `plan` in the checkout with the terminal's stdio and its
/// sessions in `sessions`, and answers with omp's exit.
fn run_omp(
    plan: &DocView,
    root: &Path,
    branch: &str,
    state_dir: &Path,
    sessions: &Path,
    launch: Launch<'_>,
) -> Result<std::process::ExitStatus, String> {
    std::fs::create_dir_all(sessions)
        .map_err(|e| format!("cannot create {}: {e}", sessions.display()))?;
    let mut command = Command::new(omp_program());
    command.arg("--session-dir").arg(sessions);
    eprintln!("ticket #{} {}", plan.number, plan.title);
    match launch {
        Launch::Fresh => {
            let file = state_dir
                .join("agents")
                .join(&plan.repo)
                .join(format!("plan-{}.md", plan.number));
            let text = zeughaus_link::without_sections(&plan.plan_text, &plan.filed);
            write_atomic(&file, text.as_bytes())?;
            let machines = std::env::var_os("ZEUGHAUS_MACHINES").is_some_and(|m| !m.is_empty());
            command.arg(format!("@{}", file.display())).arg(instruction(
                &plan.repo,
                plan.number,
                branch,
                machines,
                &plan.filed,
            ));
        }
        Launch::Resume(file, holds) => {
            eprintln!("resuming {}", file.display());
            command.arg("--resume").arg(file).arg(resume_instruction(
                &plan.repo,
                plan.number,
                branch,
                holds,
            ));
        }
    }
    command
        .env("ZEUGHAUS_PLAN", format!("{}#{}", plan.repo, plan.number))
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot start omp: {e}"))
}

/// `zh session work <host/owner/name> [--branch <branch>]`: clones the work
/// checkout of the origin when it is missing, then replaces itself with the
/// user's shell in it (in the work root when the clone failed). It returns
/// only when the shell cannot be started.
#[cfg(unix)]
pub fn work(origin: &str, branch: &str) -> Failure {
    use std::os::unix::process::CommandExt;

    let Some(root) = work_root() else {
        return Failure::failed("no work root: HOME is not set");
    };
    let dir = match checkout_of(&root, origin)
        .and_then(|dir| ensure_clone(&dir, origin, branch, None).map(|()| dir))
    {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("{e}");
            root
        }
    };
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let e = Command::new(&shell).current_dir(&dir).exec();
    Failure::failed(format!("cannot start {}: {e}", Path::new(&shell).display()))
}

#[cfg(not(unix))]
pub fn work(_origin: &str, _branch: &str) -> Failure {
    Failure::failed("zh session work is not supported on this platform")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use zeughaus_link::{DocLink, FiledTicket, LinkKind, TicketComment};

    #[test]
    fn a_checkout_is_cloned_over_ssh_from_its_origin() {
        assert_eq!(
            clone_url("git.doodleshnookie.net/tuco86/zeughaus"),
            "git@git.doodleshnookie.net:tuco86/zeughaus.git"
        );
        assert_eq!(
            clone_url("git.example.org:2222/o/r"),
            "ssh://git@git.example.org:2222/o/r.git"
        );
        assert_eq!(
            clone_url("github.com/griasdi/griasdi"),
            "git@github.com:griasdi/griasdi.git"
        );
    }

    fn ticket(number: u64, title: &str, state: DocState, links: Vec<DocLink>) -> DocView {
        DocView {
            repo: "demo".to_owned(),
            number,
            kind: DocKind::Ticket,
            title: title.to_owned(),
            state,
            source: "user".to_owned(),
            created: 1,
            changed: 1,
            approved: None,
            released: None,
            links,
            merged: Vec::new(),
            into: None,
            runs_on: Vec::new(),
            placement: Vec::new(),
            body: String::new(),
            plan_text: String::new(),
            revision: 0,
            planner: None,
            auto_approve: false,
            feedback: String::new(),
            onboard: None,
            note: String::new(),
            waits_for: Vec::new(),
            filed: Vec::new(),
            comments: Vec::new(),
            suggestion: None,
            report: None,
        }
    }

    #[test]
    fn a_ticket_brief_names_its_links_both_ways() {
        let link = |kind, number, repo: Option<&str>| DocLink {
            kind,
            number,
            repo: repo.map(str::to_owned),
        };
        let mut planned = ticket(
            3,
            "Tickets",
            DocState::Planning,
            vec![
                link(LinkKind::DependsOn, 1, None),
                link(LinkKind::Related, 9, None),
                // weida's #5 is another ticket than this repository's.
                link(LinkKind::DependsOn, 5, Some("weida")),
            ],
        );
        planned.body = "# Tickets\n\nDo it.\n\n".to_owned();
        let docs = vec![
            ticket(1, "Claims", DocState::Done, Vec::new()),
            planned.clone(),
            ticket(
                5,
                "Popout",
                DocState::Open,
                vec![link(LinkKind::DependsOn, 3, None)],
            ),
        ];
        assert_eq!(
            ticket_brief(&planned, &docs, 1),
            "# #3 Tickets\n\nDo it.\n\n## Links\n\n\
             - depends on #1 Claims (done)\n\
             - related to #9\n\
             - depends on #weida-5\n\
             - blocks #5 Popout (open)\n"
        );
        let mut bare = ticket(4, "Plan only", DocState::Planning, Vec::new());
        assert_eq!(
            ticket_brief(&bare, &[], 1),
            "# #4 Plan only\n\n(no proposal text: this ticket started as a plan)\n"
        );
        bare.comments = vec![TicketComment {
            author: "hannes@tuco-pc".to_owned(),
            at: 1,
            text: "Still needed.\nAlso on Windows.".to_owned(),
        }];
        assert!(ticket_brief(&bare, &[], 7_201).ends_with(
            "\n## Comments\n\n- hannes@tuco-pc, 2h ago:\n  Still needed.\n  Also on Windows.\n"
        ));
    }

    #[test]
    fn a_master_is_told_which_sections_were_filed_elsewhere() {
        let plain = instruction("demo", 4, "main", false, &[]);
        assert!(!plain.contains("sections"), "{plain}");
        let filed = [
            FiledTicket {
                repo: "weida".to_owned(),
                number: 7,
                title: "Keep the corpus".to_owned(),
            },
            FiledTicket {
                repo: "demo".to_owned(),
                number: 5,
                title: "Later".to_owned(),
            },
        ];
        let told = instruction("demo", 4, "main", false, &filed);
        assert!(
            told.ends_with(
                " Its sections for other tickets were filed as tickets of their own and are \
                 left out of the attached plan: #weida-7 (Keep the corpus), #5 (Later)."
            ),
            "{told}"
        );
    }
}

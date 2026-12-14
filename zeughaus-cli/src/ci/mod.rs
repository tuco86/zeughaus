//! The CI commands of `zh`: one question to the CI per command, answered on
//! stdout.
//!
//! The CI is the one `--ci` names, else `$ZEUGHAUS_CI` (an agent session's),
//! else the first of `ci = [..]` in the state directory's `zeughaus.toml`,
//! else the `ci` of its `enlist.toml`, dialled as the principal of that
//! directory's `client.pem`: the same one an editor on this machine is.
//!
//! - [`tools`]: the questions and the text they answer with;
//! - [`docs`]: tickets as text;
//! - [`client`]: the CI's `/ci`, `/manual` and `/state` exchanges;
//! - [`repo`]: a checkout, and the CI's view of the repository it belongs to;
//! - [`snapshot`]: a working tree and its path dependencies as git bundles.

pub(crate) mod client;
pub(crate) mod docs;
#[cfg(test)]
mod fixtures;
pub(crate) mod repo;
mod snapshot;
mod tools;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use zeughaus_link::ci::{includes_named, plan_title, runs_on_named};
use zeughaus_link::names::valid_name;
use zeughaus_link::{
    AskQuestion, AskReply, CiReply, CiRequest, ClaimHolder, ClaimSubject, ClaimView, MachineView,
    Planner, SessionView,
};

use self::client::{Client, Link};
use self::tools::{
    LogArgs, OnboardArgs, PipelineArgs, PipelinesArgs, PlanDoneArgs, ProposalArgs, RepoArgs,
    RepoOnlyArgs, RunArgs, RunJobsArgs, StateArgs, StateDeleteArgs, StateGetArgs, TimingArgs,
    Toolbox, WaitEnd, find, given_secs, pipeline_text, read_doc,
};
pub(crate) use self::tools::{is_sha_prefix, unexpected};
use crate::cli::{
    AskCommand, CiCommand, ClaimCommand, ClaimKind, JobCommand, PipelineCommand, RepoArg,
    RepoCommand, StateCommand, TicketCommand,
};
use crate::exit::{Answer, Failure};

/// Runs one CI command on a runtime of its own, with the client of the CI
/// this process dials and the toolbox that asks it; the connections close
/// before it returns.
pub fn run<F, Fut>(ci: Option<String>, state_dir: &Path, command: F) -> Result<Answer, Failure>
where
    F: FnOnce(Arc<Client>, Toolbox) -> Fut,
    Fut: Future<Output = Result<Answer, Failure>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Failure::failed(format!("cannot start the async runtime: {e}")))?;
    // A missing CI is the client's error on its first question: a command
    // that reads a checkout first says what is wrong with it whatever the
    // CI is doing.
    let client = Arc::new(Client::new(Link::resolve(ci, state_dir)));
    let toolbox = Toolbox::new(Arc::clone(&client));
    runtime.block_on(async {
        let answered = command(Arc::clone(&client), toolbox).await;
        client.shutdown().await;
        answered
    })
}

/// `zh ci ...`.
pub async fn ci(toolbox: &Toolbox, command: CiCommand) -> Result<Answer, Failure> {
    match command {
        CiCommand::Status => toolbox.status().await,
    }
}

/// `zh repo ...`.
pub async fn repo(toolbox: &Toolbox, command: RepoCommand) -> Result<Answer, Failure> {
    match command {
        RepoCommand::Show { path } => toolbox.ci_repo(RepoArgs { path }).await,
    }
}

/// `zh pipeline ...`.
pub async fn pipeline(
    client: &Client,
    toolbox: &Toolbox,
    command: PipelineCommand,
) -> Result<Answer, Failure> {
    match command {
        PipelineCommand::List {
            channel,
            limit,
            repo,
        } => {
            let args = PipelinesArgs {
                repo: repo.repo,
                channel,
                limit,
            };
            toolbox.pipelines(args).await
        }
        PipelineCommand::Show { number, repo } => {
            let args = PipelineArgs {
                repo: repo.repo,
                number,
            };
            toolbox.pipeline(args).await
        }
        PipelineCommand::Find { sha, repo } => {
            let repo = toolbox.repo_or_checkout(repo.repo).await?;
            match find(client, &repo, &sha).await? {
                Some(view) => Ok(Answer::new(
                    pipeline_text(&view),
                    json!({ "pipeline": view }),
                )),
                None => Err(Failure::not_found(format!(
                    "no pipeline of {sha} in {repo}"
                ))),
            }
        }
        PipelineCommand::Wait {
            number,
            sha,
            job,
            expected_minutes,
            limit_minutes,
            repo,
        } => {
            let given = given_secs(expected_minutes)?;
            let limit = Duration::from_secs(limit_minutes.saturating_mul(60));
            let waited = toolbox
                .wait(repo.repo, number, sha, job, given, limit)
                .await?;
            if waited.end == WaitEnd::RanOut {
                let what = waited.text.lines().next().unwrap_or_default();
                return Err(Failure::no_answer(format!(
                    "not settled within {limit_minutes} min: {what}"
                ))
                .with_hint("`zh pipeline wait` again waits on"));
            }
            Ok(waited.into_answer())
        }
        PipelineCommand::Timing {
            number,
            job,
            top,
            repo,
        } => {
            let args = TimingArgs {
                repo: repo.repo,
                number,
                job,
                top,
            };
            toolbox.timing(args).await
        }
        PipelineCommand::Rerun { number, repo } => {
            let args = PipelineArgs {
                repo: repo.repo,
                number,
            };
            toolbox.rerun(args).await
        }
        PipelineCommand::Cancel { number, repo } => {
            let args = PipelineArgs {
                repo: repo.repo,
                number,
            };
            toolbox.cancel(args).await
        }
        PipelineCommand::Run { event, repo } => {
            let args = RunArgs {
                repo: repo.repo,
                event: event.name().to_owned(),
            };
            toolbox.ci_run(args).await
        }
        PipelineCommand::Responsible { number, repo } => {
            responsible(client, toolbox, number, repo).await
        }
    }
}

/// `zh pipeline responsible`: who is responsible for a pipeline's failure.
async fn responsible(
    client: &Client,
    toolbox: &Toolbox,
    number: u64,
    repo: RepoArg,
) -> Result<Answer, Failure> {
    let repo = toolbox.repo_or_checkout(repo.repo).await?;
    let request = CiRequest::Responsible {
        repo: repo.clone(),
        number,
    };
    let claim = match client.ci(request).await? {
        CiReply::Responsible { claim } => claim,
        other => return Err(unexpected(&other)),
    };
    let text = responsible_text(&repo, number, claim.as_ref());
    let ours = env_holder()
        .zip(claim.as_ref())
        .is_some_and(|(holder, claim)| claim.holder.same(&holder));
    let json = json!(ClaimAnswer {
        ours,
        claim: claim.as_ref(),
        text: &text,
    });
    Ok(Answer::new(text, json))
}

/// `zh job ...`.
pub async fn job(toolbox: &Toolbox, command: JobCommand) -> Result<Answer, Failure> {
    match command {
        JobCommand::Log {
            number,
            job,
            tail,
            lines,
            pattern,
            context,
            timestamps,
            repo,
        } => {
            let args = LogArgs {
                repo: repo.repo,
                number,
                job,
                tail,
                timestamps,
                lines,
                pattern,
                context,
            };
            toolbox.log(args).await
        }
        JobCommand::Run {
            jobs,
            path,
            wait_seconds,
            expected_minutes,
        } => {
            let args = RunJobsArgs {
                jobs,
                path,
                wait_seconds,
                expected_minutes,
            };
            Ok(toolbox.run_jobs(args).await?.into_answer())
        }
    }
}

/// `zh state ...`.
pub async fn state(toolbox: &Toolbox, command: StateCommand) -> Result<Answer, Failure> {
    match command {
        StateCommand::List { name, repo } => {
            let args = StateArgs {
                repo: repo.repo,
                name,
            };
            toolbox.state(args).await
        }
        StateCommand::Get {
            name,
            dir,
            version,
            repo,
        } => {
            let args = StateGetArgs {
                repo: repo.repo,
                name,
                version,
                dir,
            };
            toolbox.state_get(args).await
        }
        StateCommand::Delete {
            name,
            version,
            repo,
        } => {
            let args = StateDeleteArgs {
                repo: repo.repo,
                name,
                version,
            };
            toolbox.state_delete(args).await
        }
    }
}

/// `zh ticket ...`.
pub async fn ticket(
    client: &Client,
    toolbox: &Toolbox,
    command: TicketCommand,
) -> Result<Answer, Failure> {
    match command {
        TicketCommand::List { repo } => toolbox.docs(RepoOnlyArgs { repo: repo.repo }).await,
        TicketCommand::Read { number, repo } => {
            let args = PipelineArgs {
                repo: repo.repo,
                number,
            };
            toolbox.doc_read(args).await
        }
        TicketCommand::Propose {
            repo,
            path,
            body_file,
            runs_on,
        } => {
            let args = ProposalArgs {
                path,
                repo,
                body: read_text(&body_file)?,
                runs_on,
            };
            toolbox.proposal_write(args).await
        }
        TicketCommand::Onboard {
            name,
            path,
            url,
            body_file,
            default_branch,
            grants,
            prerequisites,
        } => {
            let mut granted: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (secret, events) in grants {
                granted.entry(secret).or_default().extend(events);
            }
            let args = OnboardArgs {
                path,
                url,
                name,
                body: read_text(&body_file)?,
                default_branch,
                grants: granted,
                prerequisites,
            };
            toolbox.onboard_request(args).await
        }
        TicketCommand::Done {
            number,
            report_file,
            repo,
        } => {
            let args = PlanDoneArgs {
                repo: repo.repo,
                number,
                report: read_text(&report_file)?,
            };
            toolbox.plan_done(args).await
        }
        TicketCommand::Reevaluate { number, repo } => {
            let repo = toolbox.repo_or_checkout(repo.repo).await?;
            reevaluate(client, &repo, number).await
        }
        TicketCommand::WritePlan {
            file,
            ticket,
            omp_session,
            repo,
        } => {
            let plan = read_text(&file)?;
            let repo = toolbox.repo_or_checkout(repo.repo).await?;
            write_plan(client, repo, ticket, omp_session.as_deref(), plan).await
        }
    }
}

/// `zh ticket reevaluate`: asks the CI's advice model about the ticket and
/// answers with the suggestion it kept.
async fn reevaluate(client: &Client, repo: &str, number: u64) -> Result<Answer, Failure> {
    let request = CiRequest::Reevaluate {
        repo: repo.to_owned(),
        number,
    };
    match client.ci(request).await? {
        CiReply::Accepted => {}
        other => return Err(unexpected(&other)),
    }
    let doc = read_doc(client, repo, number).await?;
    let Some(suggestion) = &doc.suggestion else {
        return Err(Failure::no_answer("the CI kept no suggestion"));
    };
    let text = format!(
        "#{number} {}",
        docs::suggestion_text(suggestion, crate::now_secs())
    );
    Ok(Answer::new(text, json!({ "doc": doc })))
}

/// `zh ticket write-plan`: stores the plan, titled by its first heading and
/// including the tickets its `Includes:` line names, on ticket `ticket` (the
/// one a plan session works on) or as a new ticket; either is then in
/// review.
async fn write_plan(
    client: &Client,
    repo: String,
    ticket: Option<u64>,
    omp_session: Option<&Path>,
    plan: String,
) -> Result<Answer, Failure> {
    let includes = includes_named(&plan).map_err(Failure::usage)?;
    let runs_on = runs_on_named(&plan).map_err(Failure::usage)?;
    // A Refine resumes the session on the runner that wrote the plan, so
    // the session is kept only together with that runner: its file by
    // canonical path, or an omp session id as given.
    let runner = std::env::var("ZEUGHAUS_RUNNER")
        .ok()
        .filter(|name| valid_name(name));
    let planner = runner.zip(omp_session).and_then(|(runner, session)| {
        let omp_session = match std::fs::canonicalize(session) {
            Ok(file) if file.is_file() => file.to_string_lossy().into_owned(),
            _ if crate::agents::is_session_id(session) => session.to_string_lossy().into_owned(),
            _ => return None,
        };
        Some(Planner {
            runner,
            omp_session,
        })
    });
    let request = CiRequest::PlanWrite {
        repo: repo.clone(),
        number: ticket,
        title: plan_title(&plan),
        plan,
        includes,
        runs_on,
        source: repo.clone(),
        planner,
    };
    let number = match client.ci(request).await? {
        CiReply::DocCreated { number } => number,
        other => return Err(unexpected(&other)),
    };
    let text = format!("stored the plan as ticket #{number} of {repo} for review");
    let json = json!(WrittenAnswer {
        repo: &repo,
        number,
    });
    Ok(Answer::new(text, json))
}

/// The text of `file`, or of stdin for `-`; an empty one is no text.
fn read_text(file: &Path) -> Result<String, Failure> {
    let (body, name) = if file == Path::new("-") {
        let mut body = String::new();
        std::io::stdin()
            .read_to_string(&mut body)
            .map_err(|e| Failure::failed(format!("cannot read stdin: {e}")))?;
        (body, "stdin".to_owned())
    } else {
        let body = std::fs::read_to_string(file)
            .map_err(|e| Failure::failed(format!("cannot read {}: {e}", file.display())))?;
        (body, file.display().to_string())
    };
    if body.trim().is_empty() {
        return Err(Failure::failed(format!("{name} is empty")));
    }
    Ok(body)
}

/// `zh session show`: an agent session, the runners and the other live
/// sessions.
pub async fn session_show(client: &Client, id: u64) -> Result<Answer, Failure> {
    let session = match client.ci(CiRequest::Session { id }).await? {
        CiReply::Session { session } => session,
        other => return Err(unexpected(&other)),
    };
    session_answer(client, session).await
}

/// `zh session open`: a plan session without a ticket, on `runner` or one
/// the CI picks.
pub async fn session_open(
    client: &Client,
    toolbox: &Toolbox,
    runner: Option<String>,
    repo: RepoArg,
) -> Result<Answer, Failure> {
    let repo = toolbox.repo_or_checkout(repo.repo).await?;
    let session = match client.ci(CiRequest::OpenSession { repo, runner }).await? {
        CiReply::Session { session } => session,
        other => return Err(unexpected(&other)),
    };
    session_answer(client, session).await
}

/// What `session show` and `session open` answer of a session: itself, the
/// runners and the other live sessions.
async fn session_answer(client: &Client, session: SessionView) -> Result<Answer, Failure> {
    let overview = match client.ci(CiRequest::Overview).await? {
        CiReply::Overview { overview } => overview,
        other => return Err(unexpected(&other)),
    };
    let (runners, others) = session_peers(session.id, overview.machines, overview.sessions);
    let text = session_text(&session, &runners, &others);
    let json = json!(SessionAnswer {
        session: &session,
        runners: &runners,
        others: &others,
    });
    Ok(Answer::new(text, json))
}

/// `zh claim ...`, for the zeughaus terminal this process runs in.
pub async fn claim(
    client: &Client,
    toolbox: &Toolbox,
    command: ClaimCommand,
) -> Result<Answer, Failure> {
    let holder = env_holder().ok_or_else(|| Failure::failed(NOT_IN_A_TERMINAL))?;
    match command {
        ClaimCommand::Take { kind, number, repo } => {
            let repo = toolbox.repo_or_checkout(repo.repo).await?;
            let subject = subject_of(kind, repo, number);
            let request = CiRequest::Claim {
                subject: subject.clone(),
                holder,
            };
            let (claim, ours) = match client.ci(request).await? {
                CiReply::Claim { claim, ours } => (claim, ours),
                other => return Err(unexpected(&other)),
            };
            let text = claim_text(&subject, &claim, ours);
            let json = json!(ClaimAnswer {
                ours,
                claim: Some(&claim),
                text: &text,
            });
            Ok(Answer::new(text, json))
        }
        ClaimCommand::Renew => match client.ci(CiRequest::ClaimRenew { holder }).await? {
            CiReply::Accepted => Ok(Answer::new("renewed", json!({}))),
            other => Err(unexpected(&other)),
        },
        ClaimCommand::Release { kind, number, repo } => {
            let subject = match kind.zip(number) {
                Some((kind, number)) => {
                    let repo = toolbox.repo_or_checkout(repo.repo).await?;
                    Some(subject_of(kind, repo, number))
                }
                None => None,
            };
            match client
                .ci(CiRequest::ClaimRelease { holder, subject })
                .await?
            {
                CiReply::Accepted => Ok(Answer::new("released", json!({}))),
                other => Err(unexpected(&other)),
            }
        }
    }
}

/// `zh ask ...`, for the zeughaus terminal this process runs in.
pub async fn ask(client: &Client, command: AskCommand) -> Result<Answer, Failure> {
    let holder = env_holder().ok_or_else(|| Failure::failed(NOT_IN_A_TERMINAL))?;
    match command {
        AskCommand::Post { file } => {
            let cannot_read =
                |e: String| Failure::failed(format!("cannot read {}: {e}", file.display()));
            let body = std::fs::read_to_string(&file).map_err(|e| cannot_read(e.to_string()))?;
            let ask: AskFile =
                serde_json::from_str(&body).map_err(|e| cannot_read(e.to_string()))?;
            let post = CiRequest::AskPost {
                holder: holder.clone(),
                repo: ask.repo,
                doc: ask.doc,
                questions: ask.questions,
            };
            let mut id = post_ask(client, &post).await?;
            loop {
                tokio::time::sleep(ASK_POLL).await;
                let poll = CiRequest::AskPoll {
                    id,
                    holder: holder.clone(),
                };
                match client.ci(poll).await {
                    Ok(CiReply::Ask { ask }) => {
                        if let Some(replies) = ask.answer {
                            let _ = client.ci(CiRequest::AskClose { holder }).await;
                            let json = json!(AskAnswered { replies: &replies });
                            return Ok(Answer::new(replies_text(&replies), json));
                        }
                    }
                    // The CI restarted or let the ask expire: ask again.
                    Err(e) if e.message.starts_with("no ask ") => {
                        if let Ok(new) = post_ask(client, &post).await {
                            id = new;
                        }
                    }
                    // The next poll tries a fresh connection.
                    Ok(_) | Err(_) => {}
                }
            }
        }
        AskCommand::Close => match client.ci(CiRequest::AskClose { holder }).await? {
            CiReply::Accepted => Ok(Answer::new("closed", json!({}))),
            other => Err(unexpected(&other)),
        },
    }
}

/// One line per answer: `<id>: <choices>`, a typed answer last.
fn replies_text(replies: &[AskReply]) -> String {
    replies
        .iter()
        .map(|reply| {
            let mut answer = reply.selected.clone();
            answer.extend(reply.custom.clone());
            format!("{}: {}\n", reply.id, answer.join(", "))
        })
        .collect()
}

/// The holder a terminal names: a valid runner name and a terminal id, and
/// the CI session in it when there is one.
pub(crate) fn holder_of(
    runner: Option<&str>,
    terminal: Option<&str>,
    session: Option<&str>,
) -> Option<ClaimHolder> {
    let runner = runner.filter(|name| valid_name(name))?;
    let terminal = terminal?.parse::<u64>().ok()?;
    Some(ClaimHolder {
        runner: runner.to_owned(),
        terminal,
        session: session.and_then(|id| id.parse::<u64>().ok()),
    })
}

/// The holder of the zeughaus terminal this process runs in, if it runs in
/// one.
pub(crate) fn env_holder() -> Option<ClaimHolder> {
    let var = |name: &str| std::env::var(name).ok();
    holder_of(
        var("ZEUGHAUS_RUNNER").as_deref(),
        var("ZEUGHAUS_TERMINAL").as_deref(),
        var("ZEUGHAUS_SESSION").as_deref(),
    )
}

/// What a claim is on.
fn subject_of(kind: ClaimKind, repo: String, number: u64) -> ClaimSubject {
    match kind {
        ClaimKind::Ticket => ClaimSubject::Ticket { repo, number },
        ClaimKind::Pipeline => ClaimSubject::Pipeline { repo, number },
    }
}

/// The JSON `ticket write-plan` prints.
#[derive(Serialize)]
struct WrittenAnswer<'a> {
    repo: &'a str,
    number: u64,
}

/// The JSON `session show` and `session open` print.
#[derive(Serialize)]
struct SessionAnswer<'a> {
    session: &'a SessionView,
    runners: &'a [MachineView],
    others: &'a [SessionView],
}

/// The JSON `claim take` and `pipeline responsible` print.
#[derive(Serialize)]
struct ClaimAnswer<'a> {
    ours: bool,
    claim: Option<&'a ClaimView>,
    text: &'a str,
}

/// The file `ask post` posts: omp's `ask` parameters and what the session
/// works on.
#[derive(Deserialize)]
struct AskFile {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    doc: Option<u64>,
    questions: Vec<AskQuestion>,
}

/// The JSON `ask post` prints.
#[derive(Serialize)]
struct AskAnswered<'a> {
    replies: &'a [AskReply],
}

/// How often `ask post` polls its ask, which also renews its lease.
const ASK_POLL: Duration = Duration::from_secs(2);

/// Posts an ask; the id the CI gave it.
async fn post_ask(client: &Client, request: &CiRequest) -> Result<u64, Failure> {
    match client.ci(request.clone()).await? {
        CiReply::Ask { ask } => Ok(ask.id),
        other => Err(unexpected(&other)),
    }
}

const NOT_IN_A_TERMINAL: &str =
    "not in a zeughaus terminal: ZEUGHAUS_RUNNER and ZEUGHAUS_TERMINAL are unset";

/// Who is responsible for pipeline `number` of `repo`, as `pipeline
/// responsible` says it.
fn responsible_text(repo: &str, number: u64, claim: Option<&ClaimView>) -> String {
    match claim {
        Some(claim) if claim.subject.number() == number => {
            format!("responsible for {repo} #{number}: {}", claim.holder_text())
        }
        Some(claim) => format!(
            "responsible for {repo} #{number}: {} (holds #{})",
            claim.holder_text(),
            claim.subject.number()
        ),
        None => format!("nobody holds {repo} #{number} or an earlier failure of its jobs"),
    }
}

/// What `claim take` says: the subject is ours now, or who holds it.
fn claim_text(subject: &ClaimSubject, claim: &ClaimView, ours: bool) -> String {
    if ours {
        format!("claimed {}", subject.text())
    } else {
        format!("{} is held by {}", subject.text(), claim.holder_text())
    }
}

/// The runners among the CI's machines, and the live sessions other than
/// session `id`: what [`session_text`] tells a session about its peers.
fn session_peers(
    id: u64,
    machines: Vec<MachineView>,
    sessions: Vec<SessionView>,
) -> (Vec<MachineView>, Vec<SessionView>) {
    let runners = machines
        .into_iter()
        .filter(|m| m.kind == "runner")
        .collect();
    let others = sessions
        .into_iter()
        .filter(|s| s.id != id && s.state.is_live())
        .collect();
    (runners, others)
}

/// What an agent session is told about itself and the runners around it.
fn session_text(session: &SessionView, runners: &[MachineView], others: &[SessionView]) -> String {
    let doc = |s: &SessionView| s.doc.map(|n| format!(" #{n}")).unwrap_or_default();
    let runner_of = |name: &str| runners.iter().find(|r| r.name == name);
    let mut text = format!(
        "session {} {} {}{} ({})\n",
        session.id,
        session.kind.name(),
        session.repo,
        doc(session),
        session.state.name()
    );
    let host = runner_of(&session.runner);
    text.push_str(&format!(
        "runs on {}: labels {}; addresses {}\n",
        session.runner,
        host.map(|r| r.labels.join(",")).unwrap_or_default(),
        host.map(|r| r.addresses.join(", ")).unwrap_or_default()
    ));
    if !session.machines.is_empty() {
        text.push_str("machines:\n");
        for machine in &session.machines {
            text.push_str(&format!(
                "  {} ssh {} labels {}\n",
                machine.name,
                machine.ssh.as_deref().unwrap_or("-"),
                machine.labels.join(",")
            ));
        }
    }
    if !others.is_empty() {
        text.push_str("other live sessions:\n");
        for other in others {
            text.push_str(&format!(
                "  #{} {} {}{} on {}\n",
                other.id,
                other.kind.name(),
                other.repo,
                doc(other),
                other.runner
            ));
        }
    }
    text.push_str("runners:\n");
    for runner in runners {
        text.push_str(&format!(
            "  {} {}{} {}\n",
            runner.name,
            runner.status,
            if runner.sessions { " sessions" } else { "" },
            runner.labels.join(",")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_holder_needs_a_valid_runner_and_a_numeric_terminal() {
        assert_eq!(
            holder_of(Some("atik"), Some("7"), Some("38")),
            Some(ClaimHolder {
                runner: "atik".to_owned(),
                terminal: 7,
                session: Some(38)
            })
        );
        assert_eq!(
            holder_of(Some("atik"), Some("7"), None).map(|h| h.session),
            Some(None)
        );
        assert_eq!(holder_of(Some("atik"), None, None), None);
        assert_eq!(holder_of(Some("atik"), Some("seven"), None), None);
        assert_eq!(holder_of(Some("Atik PC"), Some("7"), None), None);
        assert_eq!(holder_of(None, Some("7"), None), None);
    }

    #[test]
    fn answers_are_one_line_each() {
        let reply = |id: &str, selected: &[&str], custom: Option<&str>| AskReply {
            id: id.to_owned(),
            selected: selected.iter().map(|s| (*s).to_owned()).collect(),
            custom: custom.map(str::to_owned),
        };
        assert_eq!(
            replies_text(&[
                reply("store", &["sqlite"], None),
                reply("ttl", &[], Some("30 days")),
                reply("both", &["a", "b"], Some("c")),
            ]),
            "store: sqlite\nttl: 30 days\nboth: a, b, c\n"
        );
    }

    /// The omp plugin ports `session show`; both are held to the same cases.
    #[test]
    fn the_session_text_matches_the_shared_plugin_fixtures() {
        #[derive(Deserialize)]
        struct Case {
            name: String,
            session: SessionView,
            machines: Vec<MachineView>,
            sessions: Vec<SessionView>,
            text: String,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../../omp-plugin/fixtures/session.json"))
                .expect("session.json");
        for case in cases {
            let (runners, others) = session_peers(case.session.id, case.machines, case.sessions);
            let actual = session_text(&case.session, &runners, &others);
            assert_eq!(actual, case.text, "{}", case.name);
        }
    }

    /// The omp plugin ports `claim take` and `pipeline responsible`; both are
    /// held to the same cases.
    #[test]
    fn the_claim_texts_match_the_shared_plugin_fixtures() {
        #[derive(Deserialize)]
        struct ClaimCase {
            name: String,
            subject: ClaimSubject,
            claim: ClaimView,
            ours: bool,
            text: String,
        }
        #[derive(Deserialize)]
        struct ResponsibleCase {
            name: String,
            repo: String,
            number: u64,
            claim: Option<ClaimView>,
            text: String,
        }
        #[derive(Deserialize)]
        struct Cases {
            claim: Vec<ClaimCase>,
            responsible: Vec<ResponsibleCase>,
        }
        let cases: Cases =
            serde_json::from_str(include_str!("../../../omp-plugin/fixtures/claims.json"))
                .expect("claims.json");
        for case in cases.claim {
            let actual = claim_text(&case.subject, &case.claim, case.ours);
            assert_eq!(actual, case.text, "{}", case.name);
        }
        for case in cases.responsible {
            let actual = responsible_text(&case.repo, case.number, case.claim.as_ref());
            assert_eq!(actual, case.text, "{}", case.name);
        }
    }
}

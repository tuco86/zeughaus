//! `zeughaus-ci [--state-dir DIR] <command>`: running the service, checking
//! a `.zeughaus-ci` folder, queueing a pipeline, reading their state, and
//! the forge token and OpenBao checks.
//!
//! `check` reads the folder, and the state directory's `ci.toml` when there
//! is one, to place every job as a pipeline would; `plan` reads only the
//! folder; the others read `ci.toml`. Only `serve` is the service: `run`
//! drops an event into the inbox its scheduler drains, `status` and `log`
//! read its records, and `forget` deletes one. They read the state
//! directory while the service is down too, which makes them the offline
//! admin of the CI host.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::builder::PossibleValue;
use clap::{Parser, Subcommand};
use zeughaus_link::credentials;

use crate::CI_DIR;
use crate::channels::{CHANNELS_FILE, Channels};
use crate::config::CiConfig;
use crate::event::{self, CiEvent, EventKind, Upstream, UpstreamDone};
use crate::excerpt;
use crate::header::JobDef;
use crate::pipeline::{self, Pattern};
use crate::scheduler::{self, JobStatus, PipelineStatus, place_job, place_name};
use crate::secrets::{self, Secrets};
use crate::streak;

/// The zeughaus CI: the service, and the offline admin of its state.
#[derive(Debug, Parser)]
#[command(name = "zeughaus-ci")]
struct Cli {
    /// The state directory, instead of `ZEUGHAUS_STATE_DIR` or the
    /// platform's default.
    #[arg(long, global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Runs the CI service until it is stopped.
    Serve(crate::service::Args),
    /// Validates a .zeughaus-ci folder as a pipeline would, placement included where ci.toml is.
    Check {
        /// The folder to check.
        #[arg(value_name = "DIR", default_value = CI_DIR)]
        dir: PathBuf,
    },
    /// Shows the channel and the jobs an event selects from a .zeughaus-ci folder.
    Plan {
        /// The folder to read.
        #[arg(long, value_name = "DIR", default_value = CI_DIR)]
        dir: PathBuf,
        #[command(subcommand)]
        event: PlanEvent,
    },
    /// Queues a pipeline of a repository of ci.toml.
    Run {
        /// The repository, as ci.toml names it.
        repo: String,
        #[command(subcommand)]
        event: RunEvent,
    },
    /// Shows each default branch's state and the newest pipelines.
    Status {
        /// How many pipelines to show.
        #[arg(value_name = "N", default_value_t = 10)]
        count: usize,
    },
    /// Prints a job's log as plain text.
    Log {
        /// The repository.
        repo: String,
        /// The pipeline's number, with or without its `#`.
        #[arg(value_parser = pipeline_number)]
        pipeline: u64,
        /// The job's name.
        job: String,
        /// Prints only the last N lines.
        #[arg(long, value_name = "N")]
        tail: Option<usize>,
    },
    /// Deletes one finished pipeline record and its transcripts.
    Forget {
        /// The repository.
        repo: String,
        /// The pipeline's number, with or without its `#`.
        #[arg(value_parser = pipeline_number)]
        pipeline: u64,
    },
    /// Checks the forge token of a repository of ci.toml.
    ForgeCheck {
        /// The repository, as ci.toml names it.
        repo: String,
    },
    /// Reads every secret ci.toml names from OpenBao once.
    SecretsCheck,
    /// Prints the OpenBao policy of each repository's job tokens as JSON.
    JobPolicies,
    /// Prints this binary's version and build.
    Version,
    /// Shows what the self-updater installed, or goes back to the build before.
    Update {
        #[arg(value_parser = [
            PossibleValue::new("status").help("The channel followed and the builds installed"),
            PossibleValue::new("rollback").help("Puts the build before back in place"),
        ])]
        action: String,
    },
    /// Installs the unpacked release on this host as the CI's user service.
    Install {
        #[command(subcommand)]
        profile: InstallProfile,
    },
}

/// The event `plan` selects jobs for.
#[derive(Debug, Subcommand)]
enum PlanEvent {
    /// A push to REF, or with --of a push to REF of an upstream repository.
    Push {
        /// The branch pushed to.
        #[arg(value_name = "REF")]
        git_ref: String,
        /// The upstream repository the push is to.
        #[arg(long, value_name = "REPO")]
        of: Option<String>,
    },
    /// A tag pushed.
    Tag {
        /// The tag.
        #[arg(value_name = "REF")]
        git_ref: String,
    },
    /// The end of a pipeline of an upstream repository's REF.
    Done {
        /// The upstream branch whose pipeline ended.
        #[arg(value_name = "REF")]
        git_ref: String,
        /// The upstream repository.
        #[arg(long, value_name = "REPO")]
        of: String,
    },
    /// The nightly round.
    Nightly,
}

/// The event `run` queues.
#[derive(Debug, Subcommand)]
enum RunEvent {
    /// A push to REF.
    Push {
        /// The branch.
        #[arg(value_name = "REF")]
        git_ref: String,
        /// The commit, instead of the branch's head.
        #[arg(long)]
        sha: Option<String>,
    },
    /// A tag.
    Tag {
        /// The tag.
        #[arg(value_name = "REF")]
        git_ref: String,
        /// The commit, instead of the tag's.
        #[arg(long)]
        sha: Option<String>,
    },
    /// The nightly round of the default branch.
    Nightly,
}

/// What `install` puts on this host.
#[derive(Debug, Subcommand)]
enum InstallProfile {
    /// The CI as this user's systemd service, its binary in ~/bin.
    Ci(crate::install::Args),
}

pub fn main() -> ExitCode {
    let Cli { state_dir, command } = Cli::parse();
    let state_dir = state_dir.unwrap_or_else(credentials::state_dir);
    let result = match command {
        Command::Serve(args) => return crate::service::run(args, &state_dir),
        Command::Check { dir } => check(&state_dir, &dir),
        Command::Plan { dir, event } => plan(&dir, event),
        Command::Run { repo, event } => queue(&state_dir, &repo, event),
        Command::Status { count } => status(&state_dir, count),
        Command::Log {
            repo,
            pipeline,
            job,
            tail,
        } => log(&state_dir, &repo, pipeline, &job, tail),
        Command::Forget { repo, pipeline } => forget(&state_dir, &repo, pipeline),
        Command::ForgeCheck { repo } => forge_check(&state_dir, &repo),
        Command::SecretsCheck => secrets_check(&state_dir),
        Command::JobPolicies => job_policies(&state_dir),
        // What the updater runs a new binary with before it trusts it.
        Command::Version => {
            println!(
                "{} build {}",
                env!("CARGO_PKG_VERSION"),
                zeughaus_update::manifest::own_build()
            );
            Ok(())
        }
        Command::Update { action } => std::env::current_exe()
            .map_err(|e| format!("this executable cannot be located: {e}"))
            .and_then(|exe| {
                zeughaus_update::command(&[action], &state_dir, &exe, zeughaus_update::Product::Ci)
            })
            .map(|text| println!("{text}")),
        Command::Install {
            profile: InstallProfile::Ci(args),
        } => crate::install::run(args, &state_dir).map(|line| println!("{line}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[ci] {e}");
            ExitCode::FAILURE
        }
    }
}

/// The jobs and channels of a `.zeughaus-ci` folder on disk, validated as a
/// pipeline would be.
fn load_dir(dir: &Path) -> Result<(Vec<JobDef>, Channels), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut files = Vec::new();
    let mut containerfiles = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".Containerfile") {
            containerfiles.push(name);
            continue;
        }
        let bytes = std::fs::read(entry.path())
            .map_err(|e| format!("cannot read {}: {e}", entry.path().display()))?;
        files.push((name, String::from_utf8_lossy(&bytes).into_owned()));
    }
    files.sort();
    containerfiles.sort();
    let jobs = pipeline::load_jobs(&files, &containerfiles)?;
    Ok((jobs, Channels::from_files(&files)?))
}

/// What `check` says about the header keys that parse and do nothing, one
/// line per key.
fn ignored_key_warnings(jobs: &[JobDef]) -> Vec<String> {
    jobs.iter()
        .flat_map(|job| {
            job.ignored_keys.iter().map(move |key| {
                let why = match *key {
                    "when_busy" => "no runner is ever busy",
                    _ => {
                        "a repository's jobs at one place share one workspace, and a checkout keeps ignored files"
                    }
                };
                format!("{CI_DIR}/{}: `{key}` is ignored: {why}", job.file)
            })
        })
        .collect()
}

/// Every channel a job names exists: in `channels.toml`, or one of the
/// fallback names an event without a listed channel gets.
fn check_job_channels(jobs: &[JobDef], channels: &Channels) -> Result<(), String> {
    let known = |c: &str| {
        matches!(c, "tags" | "nightly" | "upstream") || channels.names().any(|(name, ..)| name == c)
    };
    for job in jobs {
        if let Some(c) = job.channels.iter().find(|c| !known(c)) {
            return Err(format!(
                "{CI_DIR}/{}: channel `{c}` is not in {CHANNELS_FILE} and is no fallback name (tags, nightly, upstream)",
                job.file
            ));
        }
    }
    Ok(())
}

/// Validates the folder as a pipeline would, placement included when the
/// state directory has a `ci.toml`.
fn check(state_dir: &Path, dir: &Path) -> Result<(), String> {
    let (jobs, channels) = load_dir(dir)?;
    for warning in ignored_key_warnings(&jobs) {
        eprintln!("[ci] warning: {warning}");
    }
    for name in channels.ignoring_clean() {
        eprintln!(
            "[ci] warning: {CI_DIR}/{CHANNELS_FILE}: channel `{name}`: `clean` is ignored: the nightly round of a channel with `daily_cleanup = true` starts from empty workspaces"
        );
    }
    check_job_channels(&jobs, &channels)?;
    let config = match CiConfig::load(state_dir) {
        Ok(Some(config)) => Some(config),
        Ok(None) => {
            eprintln!(
                "[ci] no {} in {}: placement not checked",
                crate::config::CONFIG_FILE,
                state_dir.display()
            );
            None
        }
        Err(e) => {
            eprintln!("[ci] placement not checked: {e}");
            None
        }
    };
    if let Some(config) = &config {
        let mut problems: Vec<String> = jobs
            .iter()
            .filter_map(|job| {
                place_job(config, "check", job, |image| {
                    let path = dir.join(format!("{image}.Containerfile"));
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("cannot read {}: {e}", path.display()))
                })
                .err()
            })
            .collect();
        let unknown_upstream = |pattern: &Pattern| match pattern {
            Pattern::Upstream { repo, .. } if !config.repos.contains_key(repo) => Some(format!(
                "`{pattern}` names `{repo}`, which is no repository of ci.toml"
            )),
            _ => None,
        };
        for job in &jobs {
            for pattern in job.on.iter().filter_map(|p| Pattern::parse(p).ok()) {
                if let Some(problem) = unknown_upstream(&pattern) {
                    problems.push(format!("{CI_DIR}/{}: on: {problem}", job.file));
                }
            }
        }
        for (name, patterns, _) in channels.names() {
            for problem in patterns.iter().filter_map(unknown_upstream) {
                problems.push(format!(
                    "{CI_DIR}/{CHANNELS_FILE}: channel `{name}`: {problem}"
                ));
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
    }
    for job in jobs {
        let mut triggers = if job.on.is_empty() {
            format!("needs: {}", job.needs.join(", "))
        } else {
            format!("on: {}", job.on.join(", "))
        };
        if !job.state.is_empty() {
            triggers.push_str(&format!(
                "  state: {} (save {})",
                job.state.join(", "),
                job.state_save.as_str()
            ));
        }
        println!("{:<20} {:<20} {}", job.name, place_name(&job), triggers);
    }
    for (name, patterns, daily_cleanup) in channels.names() {
        let on: Vec<String> = patterns.iter().map(Pattern::to_string).collect();
        let daily_cleanup = if daily_cleanup {
            " (daily cleanup)"
        } else {
            ""
        };
        println!("channel {name}{daily_cleanup}  on: {}", on.join(", "));
    }
    Ok(())
}

/// An event of `repo` made by hand.
fn manual_event(repo: &str, kind: EventKind, git_ref: String, sha: Option<String>) -> CiEvent {
    CiEvent {
        repo: repo.to_owned(),
        kind,
        git_ref,
        sha,
        actor: "manual".to_owned(),
        delivery: None,
        upload: None,
        upstream: None,
        received: crate::now_secs(),
    }
}

/// An upstream event: a push to `git_ref` of `repo`, or with `done` the end
/// of its pipeline.
fn upstream_event(repo: String, git_ref: String, done: bool) -> CiEvent {
    CiEvent {
        upstream: Some(Upstream {
            repo,
            git_ref,
            sha: String::new(),
            done: done.then(|| UpstreamDone {
                pipeline: 0,
                jobs: Vec::new(),
            }),
        }),
        ..manual_event("", EventKind::Upstream, "main".to_owned(), None)
    }
}

fn plan(dir: &Path, event: PlanEvent) -> Result<(), String> {
    let event = match event {
        PlanEvent::Push {
            git_ref,
            of: Some(upstream),
        } => upstream_event(upstream, git_ref, false),
        PlanEvent::Push { git_ref, of: None } => manual_event("", EventKind::Push, git_ref, None),
        PlanEvent::Tag { git_ref } => manual_event("", EventKind::Tag, git_ref, None),
        PlanEvent::Done { git_ref, of } => upstream_event(of, git_ref, true),
        PlanEvent::Nightly => manual_event("", EventKind::Nightly, "main".to_owned(), None),
    };
    let (jobs, channels) = load_dir(dir)?;
    println!("channel {}", channels.of(&event));
    let selected = pipeline::select(&jobs, &event, &channels.of(&event));
    if selected.is_empty() {
        println!("no jobs");
    } else {
        println!("{}", selected.join(" "));
    }
    Ok(())
}

fn load_config(state_dir: &Path) -> Result<CiConfig, String> {
    CiConfig::load(state_dir)?.ok_or_else(|| {
        format!(
            "no {} in {}",
            crate::config::CONFIG_FILE,
            state_dir.display()
        )
    })
}

fn queue(state_dir: &Path, repo: &str, event: RunEvent) -> Result<(), String> {
    let config = load_config(state_dir)?;
    let repo_config = config
        .repos
        .get(repo)
        .ok_or_else(|| format!("unknown repo {repo}"))?;
    let event = match event {
        RunEvent::Push { git_ref, sha } => manual_event(repo, EventKind::Push, git_ref, sha),
        RunEvent::Tag { git_ref, sha } => manual_event(repo, EventKind::Tag, git_ref, sha),
        RunEvent::Nightly => manual_event(
            repo,
            EventKind::Nightly,
            repo_config.default_branch.clone(),
            None,
        ),
    };
    event::write_inbox(state_dir, &event)?;
    println!("queued");
    Ok(())
}

/// The default branch of every configured repository first (green, or which
/// jobs are red since when), then the newest `N` pipelines. The newest
/// pipeline of each repository shows the excerpt of
/// every failed job; older ones keep to one line per job.
fn status(state_dir: &Path, count: usize) -> Result<(), String> {
    let now = crate::now_secs();
    let mut out = String::new();
    if let Some(config) = CiConfig::load(state_dir)? {
        for (name, repo) in &config.repos {
            let pipelines = scheduler::load_repo_pipelines(state_dir, name);
            if pipelines.is_empty() {
                continue;
            }
            let branch = &repo.default_branch;
            let mut line = streak::of_branch(&pipelines, branch).describe(now);
            // The streak counts pipelines with jobs; a newest push without
            // a CI folder means none of it is running any more.
            if let Some(newest) = pipelines
                .iter()
                .filter(|p| streak::is_branch(p, branch))
                .max_by_key(|p| p.number)
                && newest.status == PipelineStatus::NoJobs
            {
                let _ = write!(line, "; #{}: {}", newest.number, newest.note);
            }
            let _ = writeln!(out, "{name} {branch}: {line}");
        }
        out.push('\n');
    }
    let mut seen = HashSet::new();
    for pipeline in scheduler::load_pipelines(state_dir).into_iter().take(count) {
        // A record without jobs (a setup error, no CI folder) has nothing
        // to explain; the newest one that ran something gets the long form.
        let newest = !pipeline.jobs.is_empty() && seen.insert(pipeline.repo.clone());
        let sha = pipeline.sha.as_deref().unwrap_or("-");
        let _ = writeln!(
            out,
            "{} #{} {} {} {} {} {}",
            pipeline.repo,
            pipeline.number,
            pipeline.channel(),
            pipeline.event.kind,
            pipeline.event.git_ref,
            &sha[..sha.len().min(7)],
            pipeline.status.as_str()
        );
        if !pipeline.note.is_empty() {
            let _ = writeln!(out, "  {}", pipeline.note);
        }
        for job in &pipeline.jobs {
            let _ = writeln!(
                out,
                "  {:<20} {:<10} {:<14} {}",
                job.def.name,
                job.status.as_str(),
                job.runner.as_deref().unwrap_or("-"),
                job.note
            );
            if !newest || job.status != JobStatus::Failed {
                continue;
            }
            for line in job.excerpt.iter().flat_map(|e| e.lines()) {
                let _ = writeln!(out, "    | {line}");
            }
        }
    }
    print_out(&out);
    Ok(())
}

/// A job's log as plain text, whole or its last `tail` lines.
fn log(
    state_dir: &Path,
    repo: &str,
    number: u64,
    job: &str,
    tail: Option<usize>,
) -> Result<(), String> {
    let pipeline = scheduler::load_pipeline(state_dir, repo, number)?;
    if !pipeline.jobs.iter().any(|j| j.def.name == *job) {
        return Err(format!("{repo} #{number} has no job {job}"));
    }
    let dir = scheduler::transcript_dir(state_dir, repo, number, job);
    if !dir.join("log").exists() {
        return Err(format!("{repo} #{number} {job} has no transcript"));
    }
    let text = excerpt::read_log(&dir)?;
    let lines: Vec<&str> = text.lines().collect();
    let start = tail.map_or(0, |n| lines.len().saturating_sub(n));
    let mut out = lines[start..].join("\n");
    out.push('\n');
    print_out(&out);
    Ok(())
}

/// Deletes one finished pipeline record and its transcripts: a stray
/// channel goes away with its last record.
fn forget(state_dir: &Path, repo: &str, number: u64) -> Result<(), String> {
    if !crate::config::valid_name(repo) {
        return Err(format!("{repo:?} is no repository name"));
    }
    scheduler::forget_pipeline(state_dir, repo, number)?;
    println!("forgot {repo} #{number}");
    Ok(())
}

/// A pipeline number as `status` prints it, with or without its `#`.
fn pipeline_number(arg: &str) -> Result<u64, String> {
    arg.trim_start_matches('#')
        .parse::<u64>()
        .map_err(|_| format!("{arg:?} is not a pipeline number"))
}

/// Writes to stdout, quietly stopping when the reader went away (`| head`).
fn print_out(text: &str) {
    let _ = std::io::stdout().lock().write_all(text.as_bytes());
}

fn forge_check(state_dir: &Path, repo: &str) -> Result<(), String> {
    let config = load_config(state_dir)?;
    let repo_config = config
        .repos
        .get(repo)
        .ok_or_else(|| format!("unknown repo {repo}"))?;
    let secrets = Secrets::new(config.secrets.clone(), state_dir);
    println!("{}", crate::forge::check(&secrets, repo_config)?);
    Ok(())
}

/// Every secret `ci.toml` names, read from OpenBao once.
fn secrets_check(state_dir: &Path) -> Result<(), String> {
    let config = load_config(state_dir)?;
    let secrets = Secrets::new(config.secrets.clone(), state_dir);
    for line in secrets::check(&secrets, &config)? {
        println!("{line}");
    }
    Ok(())
}

/// The OpenBao policy of each repository's job tokens, as a JSON object of
/// policy name to HCL, for `deploy/ci/openbao.sh`.
fn job_policies(state_dir: &Path) -> Result<(), String> {
    let config = load_config(state_dir)?;
    let policies = secrets::job_policies(&config)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&policies).map_err(|e| e.to_string())?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job_in(channels: &str) -> JobDef {
        let text = format!("# /// ci\n# needs = [\"a\"]\n# channels = [{channels}]\n# ///\n");
        crate::header::parse_job("b.sh", &text).unwrap().unwrap()
    }

    #[test]
    fn a_job_may_name_listed_channels_and_the_fallback_names_only() {
        let channels = Channels::from_files(&[(
            CHANNELS_FILE.to_owned(),
            "[[channel]]\nname = \"dev\"\non = [\"push main\"]\n".to_owned(),
        )])
        .unwrap();
        let ok = job_in("\"dev\", \"tags\", \"nightly\", \"upstream\"");
        assert!(check_job_channels(&[ok], &channels).is_ok());
        let err = check_job_channels(&[job_in("\"nightlyy\"")], &channels).unwrap_err();
        assert!(
            err.contains("channel `nightlyy` is not in channels.toml"),
            "{err}"
        );
        assert!(check_job_channels(&[job_in("\"manual\"")], &channels).is_err());
        assert!(check_job_channels(&[job_in("\"cron\"")], &channels).is_err());
    }

    #[test]
    fn the_keys_a_header_carries_for_nothing_are_warned_about() {
        let text = "# /// ci\n# on = [\"push main\"]\n# context = \"x\"\n# cache = [\".c\"]\n# when_busy = \"freeze\"\n# ///\n";
        let job = crate::header::parse_job("a.sh", text).unwrap().unwrap();
        let plain = crate::header::parse_job("b.sh", "# /// ci\n# on = [\"push main\"]\n# ///\n")
            .unwrap()
            .unwrap();
        let warnings = ignored_key_warnings(&[job, plain]);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].starts_with(".zeughaus-ci/a.sh: `context` is ignored: "));
        assert!(warnings[1].starts_with(".zeughaus-ci/a.sh: `cache` is ignored: "));
        assert_eq!(
            warnings[2],
            ".zeughaus-ci/a.sh: `when_busy` is ignored: no runner is ever busy"
        );
    }

    fn parse(argv: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("zeughaus-ci").chain(argv.iter().copied()))
    }

    #[test]
    fn the_command_tree_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn serve_takes_a_listen_address_and_optionally_a_hook() {
        let Command::Serve(args) = parse(&["serve", "--listen", "127.0.0.1:7444"])
            .unwrap()
            .command
        else {
            panic!("no serve")
        };
        assert_eq!(
            args,
            crate::service::Args {
                listen: "127.0.0.1:7444".parse().expect("addr"),
                hook: None,
                https: None,
            }
        );
        let cli = parse(&[
            "serve",
            "--hook",
            "127.0.0.1:8686",
            "--listen",
            "10.8.0.1:7444",
            "--https",
            "10.8.0.1:7445",
            "--state-dir",
            "/var/lib/zeughaus-ci",
        ])
        .unwrap();
        assert_eq!(
            cli.state_dir.as_deref(),
            Some(Path::new("/var/lib/zeughaus-ci"))
        );
        let Command::Serve(args) = cli.command else {
            panic!("no serve")
        };
        assert_eq!(
            args,
            crate::service::Args {
                listen: "10.8.0.1:7444".parse().expect("addr"),
                hook: Some("127.0.0.1:8686".parse().expect("addr")),
                https: Some("10.8.0.1:7445".parse().expect("addr")),
            }
        );
        assert!(parse(&["serve"]).is_err());
        assert!(parse(&["serve", "--hook", "127.0.0.1:1"]).is_err());
        assert!(parse(&["serve", "--listen"]).is_err());
        assert!(parse(&["serve", "--listen", "nowhere"]).is_err());
        assert!(parse(&["serve", "--listen", "127.0.0.1:1", "extra"]).is_err());
    }

    #[test]
    fn check_reads_the_ci_folder_unless_given_another() {
        let dir = |argv: &[&str]| match parse(argv).unwrap().command {
            Command::Check { dir } => dir,
            other => panic!("{other:?}"),
        };
        assert_eq!(dir(&["check"]), Path::new(CI_DIR));
        assert_eq!(dir(&["check", "ci"]), Path::new("ci"));
        assert!(parse(&["check", "a", "b"]).is_err());
    }

    #[test]
    fn every_form_of_plan_parses() {
        let plan = |argv: &[&str]| match parse(argv).unwrap().command {
            Command::Plan { dir, event } => (dir, event),
            other => panic!("{other:?}"),
        };
        let (dir, event) = plan(&["plan", "push", "main"]);
        assert_eq!(dir, Path::new(CI_DIR));
        assert!(matches!(event, PlanEvent::Push { git_ref, of: None } if git_ref == "main"));
        let (dir, event) = plan(&["plan", "--dir", "ci", "push", "main", "--of", "weida"]);
        assert_eq!(dir, Path::new("ci"));
        assert!(matches!(
            event,
            PlanEvent::Push { git_ref, of: Some(of) } if git_ref == "main" && of == "weida"
        ));
        let (_, event) = plan(&["plan", "tag", "v1"]);
        assert!(matches!(event, PlanEvent::Tag { git_ref } if git_ref == "v1"));
        let (_, event) = plan(&["plan", "done", "main", "--of", "weida"]);
        assert!(matches!(
            event,
            PlanEvent::Done { git_ref, of } if git_ref == "main" && of == "weida"
        ));
        let (_, event) = plan(&["plan", "nightly"]);
        assert!(matches!(event, PlanEvent::Nightly));
        assert!(parse(&["plan", "done", "main"]).is_err());
        assert!(parse(&["plan", "tag", "v1", "--of", "weida"]).is_err());
        assert!(parse(&["plan", "nightly", "main"]).is_err());
        assert!(parse(&["plan", "push"]).is_err());
        assert!(parse(&["plan"]).is_err());
    }

    #[test]
    fn every_form_of_run_parses() {
        let run = |argv: &[&str]| match parse(argv).unwrap().command {
            Command::Run { repo, event } => (repo, event),
            other => panic!("{other:?}"),
        };
        let (repo, event) = run(&["run", "sim", "push", "main"]);
        assert_eq!(repo, "sim");
        assert!(matches!(event, RunEvent::Push { git_ref, sha: None } if git_ref == "main"));
        let (_, event) = run(&["run", "sim", "push", "main", "--sha", "abc"]);
        assert!(matches!(
            event,
            RunEvent::Push { git_ref, sha: Some(sha) } if git_ref == "main" && sha == "abc"
        ));
        let (_, event) = run(&["run", "sim", "tag", "v1"]);
        assert!(matches!(event, RunEvent::Tag { git_ref, sha: None } if git_ref == "v1"));
        let (_, event) = run(&["run", "sim", "tag", "v1", "--sha", "abc"]);
        assert!(matches!(event, RunEvent::Tag { sha: Some(sha), .. } if sha == "abc"));
        let (_, event) = run(&["run", "sim", "nightly"]);
        assert!(matches!(event, RunEvent::Nightly));
        // Manual events come from the /manual service.
        assert!(parse(&["run", "sim", "manual"]).is_err());
        assert!(parse(&["run", "sim", "nightly", "main"]).is_err());
        assert!(parse(&["run", "sim", "push"]).is_err());
        assert!(parse(&["run", "sim"]).is_err());
    }

    #[test]
    fn the_record_commands_take_their_operands() {
        assert!(matches!(
            parse(&["status"]).unwrap().command,
            Command::Status { count: 10 }
        ));
        assert!(matches!(
            parse(&["status", "3"]).unwrap().command,
            Command::Status { count: 3 }
        ));
        assert!(parse(&["status", "x"]).is_err());
        assert!(matches!(
            parse(&["log", "sim", "#12", "hello", "--tail", "5"]).unwrap().command,
            Command::Log { repo, pipeline: 12, job, tail: Some(5) } if repo == "sim" && job == "hello"
        ));
        assert!(matches!(
            parse(&["log", "sim", "12", "hello"]).unwrap().command,
            Command::Log { tail: None, .. }
        ));
        assert!(parse(&["log", "sim", "x", "hello"]).is_err());
        assert!(parse(&["log", "sim", "12"]).is_err());
        assert!(matches!(
            parse(&["forget", "sim", "#4"]).unwrap().command,
            Command::Forget { repo, pipeline: 4 } if repo == "sim"
        ));
        assert!(parse(&["forget", "sim"]).is_err());
    }

    #[test]
    fn the_checks_and_the_updater_commands_parse() {
        assert!(matches!(
            parse(&["forge-check", "sim"]).unwrap().command,
            Command::ForgeCheck { repo } if repo == "sim"
        ));
        assert!(parse(&["forge-check"]).is_err());
        assert!(matches!(
            parse(&["secrets-check"]).unwrap().command,
            Command::SecretsCheck
        ));
        assert!(parse(&["secrets-check", "x"]).is_err());
        assert!(matches!(
            parse(&["job-policies"]).unwrap().command,
            Command::JobPolicies
        ));
        assert!(matches!(
            parse(&["version"]).unwrap().command,
            Command::Version
        ));
        assert!(parse(&["version", "x"]).is_err());
        for action in ["status", "rollback"] {
            assert!(matches!(
                parse(&["update", action]).unwrap().command,
                Command::Update { action: a } if a == action
            ));
        }
        assert!(parse(&["update", "now"]).is_err());
        let Command::Install {
            profile: InstallProfile::Ci(args),
        } = parse(&["install", "ci", "--channel", "nightly", "--no-service"])
            .unwrap()
            .command
        else {
            panic!("no install")
        };
        assert_eq!(
            args,
            crate::install::Args {
                channel: "nightly".to_owned(),
                from: None,
                no_service: true
            }
        );
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["install", "desktop"]).is_err());
        assert!(parse(&["frobnicate"]).is_err());
        assert!(parse(&[]).is_err());
    }
}

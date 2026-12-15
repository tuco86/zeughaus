//! The command line of `zh`: every command a person types, noun then verb,
//! with help on each.
//!
//! Only the shape lives here: what a command takes and what its help says.
//! `main` hands the parsed command to the module that runs it.

use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use zeughaus_link::names::valid_name;

use crate::release;

/// What `zh --help` ends with.
const AFTER_LONG_HELP: &str = "\
Output: results on stdout, messages on stderr; --json prints one JSON value instead of text.
Exit codes: 0 done, 1 failed, 2 usage, 3 not found, 4 no answer (no CI or host configured, unreachable, refused, timed out), 5 a waited-on job is late.
Repository: CI commands take --repo; without it, the repository of the checkout at the working directory.
Host: host commands take --host (alias, fingerprint or address) and --user; without them, this machine and your own user.";

#[derive(Parser, Debug)]
#[command(
    name = "zh",
    about = "The zeughaus command line: hosts and their terminals, the CI, its tickets and the \
             agent sessions.",
    disable_version_flag = true,
    arg_required_else_help = true,
    after_long_help = AFTER_LONG_HELP
)]
pub struct Cli {
    /// The state directory whose client key and files are used [default:
    /// $ZEUGHAUS_STATE_DIR, else the user's]
    #[arg(
        long,
        global = true,
        value_name = "DIR",
        help_heading = "Global options"
    )]
    pub state_dir: Option<PathBuf>,

    /// Print one JSON value instead of text
    #[arg(long, global = true, help_heading = "Global options")]
    pub json: bool,

    /// The CI to dial, by its pinned weida URL [default: $ZEUGHAUS_CI, else
    /// the first ci of zeughaus.toml, else the ci of enlist.toml]
    #[arg(
        long,
        global = true,
        value_name = "URL",
        help_heading = "Global options"
    )]
    pub ci: Option<String>,

    /// Print the version and build, as `zh version` does
    #[arg(short = 'V', long)]
    pub version: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The host and user a host command acts on.
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct HostArgs {
    /// The host: its alias, fingerprint or address [default: this machine]
    #[arg(long, value_name = "HOST", value_parser = non_empty)]
    pub host: Option<String>,

    /// The user on that host [default: your own user on this machine; on
    /// another host, the one it gives this machine's key]
    #[arg(long, value_name = "USER", value_parser = non_empty)]
    pub user: Option<String>,
}

/// The repository a CI command acts on.
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoArg {
    /// The repository as `zh ci status` lists it [default: the repository of
    /// the checkout at the working directory]
    #[arg(long, value_name = "REPO", value_parser = name)]
    pub repo: Option<String>,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum Command {
    /// The hosts this machine knows
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// The terminals of a user on a host
    Term {
        #[command(subcommand)]
        command: TermCommand,
    },
    /// The nodes of the graphs a user's worker executes
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
    /// A user's worker on a host
    Worker {
        #[command(subcommand)]
        command: WorkerCommand,
    },
    /// The maintenance tasks of this state directory's worker
    Maintenance {
        #[command(subcommand)]
        command: MaintenanceCommand,
    },
    /// The checkouts of the CI's repositories on this host
    Checkout {
        #[command(subcommand)]
        command: CheckoutCommand,
    },
    /// The CI as a whole
    Ci {
        #[command(subcommand)]
        command: CiCommand,
    },
    /// The repository of the CI a checkout is
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// The pipelines of a repository
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
    /// The jobs of a pipeline, and jobs run from the working tree
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    /// The job state stores the CI keeps between pipelines
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
    /// The tickets of a repository: proposals, plans and their execution
    Ticket {
        #[command(subcommand)]
        command: TicketCommand,
    },
    /// Agent sessions and work shells
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Who is responsible for a ticket or a pipeline
    Claim {
        #[command(subcommand)]
        command: ClaimCommand,
    },
    /// The questions an agent session puts to its user
    Ask {
        #[command(subcommand)]
        command: AskCommand,
    },
    /// The CI's Claude sign-in
    Claude {
        #[command(subcommand)]
        command: ClaudeCommand,
    },
    /// The secrets of this terminal in OpenBao
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Signed release bundles
    Release {
        #[command(subcommand)]
        command: release::Command,
    },
    /// Print the version and build of this binary.
    ///
    /// Stdout: `<version> build <n>`, the build 0 for a binary no CI
    /// stamped; --json: {"version": "<version>", "build": <n>}.
    ///
    /// Exit codes beyond 0, 1 and 2: none.
    ///
    /// Example: zh version
    Version,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum HostCommand {
    /// List every host this machine knows and the route to it now.
    ///
    /// Stdout: one line per host, `<alias> <fingerprint> <route>`, the route
    /// `local <socket>`, `direct <address>`, `ci <url>`, or `-` when nothing
    /// reaches it now; --json: [{"alias", "fingerprint", "route"}], the route
    /// null when nothing reaches it.
    ///
    /// Exit codes beyond 0, 1 and 2: none; a CI that does not answer is named
    /// on stderr and left out.
    ///
    /// Example: zh host list
    List,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum TermCommand {
    /// List the terminals of a user on a host.
    ///
    /// Stdout: one line per terminal, `<n> <kind> <state> <label>`, the live
    /// ones first, then the newest closed ones; --json: the daemon's activity
    /// entries.
    ///
    /// Exit 3: no such host. Exit 4: the host cannot be reached.
    ///
    /// Example: zh term list --host tuco-pc
    List {
        #[command(flatten)]
        on: HostArgs,
    },
    /// Print a terminal as plain text: its last history rows, then its screen.
    ///
    /// Joins the terminal as a viewer, or with --archived a log the CI
    /// archived. Stdout: the rows and the screen; --json: {"text": "..."}.
    ///
    /// Exit 3: no such host or terminal. Exit 4: the host or the CI cannot be
    /// reached.
    ///
    /// Example: zh term read 3 --rows 200
    Read {
        /// The terminal's number, as `zh term list` shows it
        #[arg(required_unless_present = "archived", conflicts_with = "archived")]
        terminal: Option<u64>,

        /// Read a log the CI archived instead: `session-<id>` of an agent
        /// session, or the name of a job run
        #[arg(long, value_name = "NAME", conflicts_with_all = ["host", "user"])]
        archived: Option<String>,

        /// How many history rows to print before the screen
        #[arg(long, value_name = "N", default_value_t = 0)]
        rows: u64,

        #[command(flatten)]
        on: HostArgs,
    },
    /// Type a text into a terminal and press Enter.
    ///
    /// Takes control of the terminal when another viewer holds it, pastes the
    /// text, presses Enter, and hands control back once the program answered
    /// or after 2 s. Type only into a terminal you opened or were pointed at.
    /// Stdout: `sent to terminal <n>`; --json: {"terminal": <n>}.
    ///
    /// Exit 3: no such host or terminal. Exit 4: the host cannot be reached.
    ///
    /// Example: zh term send 3 'cargo test'
    Send {
        /// The terminal's number, as `zh term list` shows it
        terminal: u64,

        /// The text to type; it may start with a dash
        #[arg(allow_hyphen_values = true)]
        text: String,

        #[command(flatten)]
        on: HostArgs,
    },
    /// Open a new tab with a shell and print its terminal's number.
    ///
    /// Stdout: the new terminal's number; --json: {"terminal": <n>}.
    ///
    /// Exit 3: no such host. Exit 4: the host cannot be reached or made no
    /// terminal in time.
    ///
    /// Example: zh term open --host tuco-pc
    Open {
        #[command(flatten)]
        on: HostArgs,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum NodeCommand {
    /// Press a node of a graph as a button.
    ///
    /// The worker has the press when the command returns; the run shows in
    /// the user's Triggered group. Stdout: `triggered node <id>`; --json:
    /// {"node": "<id>"}.
    ///
    /// Exit 3: no such host. Exit 4: the host or its worker cannot be
    /// reached.
    ///
    /// Example: zh node trigger 42 '{"ref":"main"}'
    Trigger {
        /// The node's id
        node: u64,

        /// What the press carries; it may start with a dash
        #[arg(allow_hyphen_values = true)]
        payload: Option<String>,

        #[command(flatten)]
        on: HostArgs,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum WorkerCommand {
    /// Hold a worker, so it starts no CI job or maintenance task, or release
    /// it.
    ///
    /// Stdout: `runner held|released; <n> run(s) live`; --json: {"held":
    /// <bool>, "live_runs": <n>}.
    ///
    /// Exit 3: no such host. Exit 4: the host or its worker cannot be
    /// reached.
    ///
    /// Example: zh worker hold on --user zeughaus
    Hold {
        /// on holds the worker, off releases it
        #[arg(value_enum)]
        state: OnOff,

        #[command(flatten)]
        on: HostArgs,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum MaintenanceCommand {
    /// List the maintenance tasks of maintain.toml with their last result.
    ///
    /// Stdout: one line per task, `<name>  every <m> min  <result>  <age>
    /// ago  <run>`, or `never`; --json: [{"name", "every_minutes", "state"}],
    /// the state the record the worker wrote, or null.
    ///
    /// Exit codes beyond 0, 1 and 2: none.
    ///
    /// Example: zh maintenance list
    List,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum CheckoutCommand {
    /// Fetch, fast-forward and prune the checkouts of the CI's repositories.
    ///
    /// Works on the work checkouts under ~/work and the agent clones, and
    /// removes a checkout idle for 72 h or a cargo target/ idle for 24 h only
    /// when nothing would be lost. Stdout: one line per action, `would ...`
    /// with --dry-run; --json: {"actions": [...]}.
    ///
    /// Exit 1: a checkout could not be worked on (its `error` line says why).
    /// Exit 4: no answer from the CI; nothing is done.
    ///
    /// Example: zh checkout tidy --dry-run
    Tidy {
        /// Say what would be done and change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// List the origins of the CI's repositories, whose checkouts tidy keeps.
    ///
    /// Stdout: one origin per line; --json: ["<origin>", ...].
    ///
    /// Exit 4: no answer from the CI.
    ///
    /// Example: zh checkout list
    List,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum CiCommand {
    /// Show the CI at a glance.
    ///
    /// Stdout: the CI's build, every channel with its newest pipeline, every
    /// runner and machine with the build it runs and its jobs, the queue, the
    /// platforms and the onboarding requests; --json: {"overview": ...}.
    ///
    /// Exit 4: no answer from the CI.
    ///
    /// Example: zh ci status
    Status,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum RepoCommand {
    /// Show which repository of the CI a checkout is, by its origin.
    ///
    /// Stdout: the default branch's state, the pipeline of HEAD, the
    /// channels, every job of its .zeughaus-ci/ with the runner and place it
    /// runs at, the runners and the platforms; --json: {"repo": ..., "text":
    /// "..."}.
    ///
    /// Exit 3: the origin is no repository of the CI (an onboarding request
    /// for it is named). Exit 4: no answer from the CI.
    ///
    /// Example: zh repo show ~/work/git.doodleshnookie.net/tuco86/weida
    Show {
        /// A directory inside the checkout [default: the working directory]
        path: Option<String>,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum PipelineCommand {
    /// List a repository's pipelines, newest first.
    ///
    /// Stdout: one line per pipeline, `#<n> <status> <event> <ref> <sha>
    /// <subject> (<actor>)`, led by its channel when no channel is named;
    /// --json: {"pipelines": [...]}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh pipeline list --channel dev --limit 5
    List {
        /// Only this channel, for example dev, nightly or release
        #[arg(long, value_name = "CHANNEL")]
        channel: Option<String>,

        /// How many pipelines [default: 10, at most 50]
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        limit: Option<u32>,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Show one pipeline with its jobs and who is responsible for it.
    ///
    /// Stdout: the pipeline's line, one line per job (a failed one with its
    /// cause and the excerpt of its output) and `responsible: <holder>`;
    /// --json: {"pipeline": ..., "responsible": "<holder>" or null}.
    ///
    /// Exit 3: no such pipeline. Exit 4: no answer from the CI.
    ///
    /// Example: zh pipeline show 269 --repo zeughaus
    Show {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Find the newest pipeline of a commit, in any channel.
    ///
    /// Stdout: the pipeline as `zh pipeline show` prints it; --json:
    /// {"pipeline": ...}.
    ///
    /// Exit 3: no pipeline of that commit. Exit 4: no answer from the CI.
    ///
    /// Example: zh pipeline find 3635dad
    Find {
        /// The start of the commit id, 4 to 40 hex digits
        #[arg(value_parser = sha)]
        sha: String,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Wait until a pipeline, or one job of it, has settled.
    ///
    /// Without a number or --sha it waits for the pipeline of the checkout's
    /// HEAD, also before the push reached the CI. It ends early when a running
    /// job reaches a multiple of its expected time; run it again to wait on.
    /// Stdout: the pipeline as `zh pipeline show` prints it, or the late job
    /// with its last lines and what else its machine runs; --json:
    /// {"pipeline": ..., "responsible": ...}.
    ///
    /// Exit 3: no such pipeline or job. Exit 4: no answer from the CI, or not
    /// settled within --limit-minutes. Exit 5: a running job is late.
    ///
    /// Example: zh pipeline wait 269 --repo zeughaus --job check-linux-amd64
    Wait {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: Option<u64>,

        /// The start of the commit id instead of the number: the newest
        /// pipeline of that commit
        #[arg(long, value_parser = sha, conflicts_with = "number")]
        sha: Option<String>,

        /// Wait for this job only; it has settled when it ended or was
        /// skipped
        #[arg(long, value_name = "JOB", value_parser = name)]
        job: Option<String>,

        /// How long a job is expected to run, 1 to 1440 [default: the median
        /// of its last 5 successful runs at its place]
        #[arg(long, value_name = "M", value_parser = clap::value_parser!(u64).range(1..=1440))]
        expected_minutes: Option<u64>,

        /// How long to wait at most
        #[arg(
            long,
            value_name = "M",
            default_value_t = 240,
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        limit_minutes: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Show where a pipeline's time went, or with --job where its output's
    /// did.
    ///
    /// Stdout: each job's assignment, start and end after the pipeline's
    /// creation with the inputs it received; with --job the lines its longest
    /// pauses follow, by number for `zh job log --lines`; --json:
    /// {"pipeline": ...} or {"timing": ...}.
    ///
    /// Exit 3: no such pipeline. Exit 4: no answer from the CI.
    ///
    /// Example: zh pipeline timing 269 --job build-linux-amd64 --top 5
    Timing {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        /// The job whose output's time to tell
        #[arg(long, value_name = "JOB", value_parser = name)]
        job: Option<String>,

        /// With --job: how many lines to name [default: 15, at most 100]
        #[arg(long, value_name = "N", requires = "job", value_parser = clap::value_parser!(u32).range(1..))]
        top: Option<u32>,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Queue a pipeline's event again, pinned to the commit it ran for.
    ///
    /// A manual run cannot be rerun, and a nightly is not rerun to check a
    /// fix. Stdout: the new pipeline's number once the CI has numbered it;
    /// --json: {"pipeline": ... or null}.
    ///
    /// Exit 3: no such pipeline. Exit 4: no answer from the CI.
    ///
    /// Example: zh pipeline rerun 268
    Rerun {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Stop a running pipeline: its jobs are killed and the rest skipped.
    ///
    /// Stdout: `accepted`; --json: {}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh pipeline cancel 269
    Cancel {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Queue a push or nightly pipeline of the default branch at its head.
    ///
    /// A nightly runs every test tier and is the owner's, no check of a
    /// change. Stdout: the new pipeline once the CI has numbered it; --json:
    /// {"pipeline": ... or null}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh pipeline run push --repo weida
    Run {
        /// push: as a push to the default branch; nightly: the repository's
        /// nightly
        #[arg(value_enum)]
        event: Event,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Say who is responsible for a pipeline's failure.
    ///
    /// That is the holder of the earliest earlier pipeline of its channel
    /// that failed one of the same jobs, else the pipeline's own. Stdout:
    /// `responsible for <repo> #<n>: <holder>`; --json: {"ours": <bool>,
    /// "claim": ... or null, "text": "..."}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh pipeline responsible 269 --repo zeughaus
    Responsible {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum JobCommand {
    /// Print a job's output, live while it runs: its last lines, the lines
    /// named, or those that match a pattern.
    ///
    /// Every line starts with its number. Stdout: the lines, and a note while
    /// the job may add more; --json: {"text": "...", "finished": <bool>}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh job log 269 check-linux-amd64 --pattern 'panicked at|FAIL \[' --context 3
    Log {
        /// The pipeline's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        /// The job's name, as `zh pipeline show` lists it
        #[arg(value_parser = name)]
        job: String,

        /// How many lines from the end [default: 200, at most 5000]
        #[arg(
            long,
            value_name = "N",
            conflicts_with_all = ["lines", "pattern"],
            value_parser = clap::value_parser!(u32).range(1..)
        )]
        tail: Option<u32>,

        /// The lines to show instead: 120-180, 120+40, 120- (to the end), -60
        /// (the last 60), comma-joined like 1-20,400-420
        #[arg(long, value_name = "SPANS", allow_hyphen_values = true)]
        lines: Option<String>,

        /// Only the lines that match this regular expression (Rust syntax),
        /// over all the stored output or within --lines
        #[arg(long, value_name = "RE", allow_hyphen_values = true)]
        pattern: Option<String>,

        /// With --pattern: the lines before and after each match [at most 20]
        #[arg(long, value_name = "N", requires = "pattern")]
        context: Option<u32>,

        /// Prefix every line with the seconds since the job's first output
        #[arg(long)]
        timestamps: bool,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Run named jobs of the repository's pipeline from the working tree.
    ///
    /// Snapshots the checkout as it is on disk (its commit, the changes to
    /// it, untracked files that are not ignored) with the sibling checkouts
    /// its Cargo path dependencies point to, and runs each job in the warm
    /// workspace of its place, where the pipeline builds too. A need on a job
    /// that is not named is dropped, and no secrets are given. Stdout: the
    /// pipeline once it has settled, or as it stands with how to wait on, or
    /// the late job; --json: {"pipeline": ..., "responsible": ...}.
    ///
    /// Exit 4: no answer from the CI, or it refused the upload. Exit 5: a
    /// running job is late.
    ///
    /// Example: zh job run build-windows-amd64 check-windows-amd64 --wait-seconds 600
    Run {
        /// The jobs: the files of .zeughaus-ci/ without their extension
        #[arg(required = true, value_name = "JOB")]
        jobs: Vec<String>,

        /// A directory inside the checkout to snapshot [default: the working
        /// directory]
        #[arg(long, value_name = "DIR")]
        path: Option<String>,

        /// How long this command may take in all, snapshot and upload
        /// included [default: 540, at most 600]
        #[arg(long, value_name = "S")]
        wait_seconds: Option<u64>,

        /// How long a job is expected to run, 1 to 1440 [default: the median
        /// of its last 5 successful runs at its place]
        #[arg(long, value_name = "M", value_parser = clap::value_parser!(u64).range(1..=1440))]
        expected_minutes: Option<u64>,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum StateCommand {
    /// List a repository's job state stores, or one store's versions.
    ///
    /// Stdout: one line per store with its newest version, size, files and
    /// age, or with --name one line per version; --json: {"states": [...]}.
    ///
    /// Exit 3: no such store. Exit 4: no answer from the CI.
    ///
    /// Example: zh state list --repo weida
    List {
        /// Only this store, one line per version
        #[arg(long, value_name = "NAME")]
        name: Option<String>,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Download one version of a store into a directory that is empty or
    /// missing.
    ///
    /// Stdout: `state <name> #<v> of <repo>: <n> files, <x> MB in <dir>`;
    /// --json: {"repo", "name", "version", "files", "bytes", "dir"}.
    ///
    /// Exit 3: no such store. Exit 4: no answer from the CI.
    ///
    /// Example: zh state get corpus --dir /tmp/corpus
    Get {
        /// The store's name, as `zh state list` lists it
        name: String,

        /// The directory to put the files in
        #[arg(long, value_name = "DIR")]
        dir: String,

        /// The version: the pipeline that saved it [default: the newest]
        #[arg(long, value_name = "V", value_parser = clap::value_parser!(u64).range(1..))]
        version: Option<u64>,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Delete one version of a store, or the whole store.
    ///
    /// The next run of its job starts from the newest version left, or
    /// empty. Stdout: what was deleted; --json: {}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh state delete corpus --version 12
    Delete {
        /// The store's name
        name: String,

        /// Only this version
        #[arg(long, value_name = "V", value_parser = clap::value_parser!(u64).range(1..))]
        version: Option<u64>,

        #[command(flatten)]
        repo: RepoArg,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum TicketCommand {
    /// List a repository's tickets, grouped by state.
    ///
    /// Stdout: one line per ticket: awaiting review, the queue in the order
    /// it runs, in progress, planning, open, then the history; --json:
    /// {"docs": [...]}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh ticket list
    List {
        #[command(flatten)]
        repo: RepoArg,
    },
    /// Show one ticket with its whole text: its links, proposal, plan,
    /// comments and report.
    ///
    /// Stdout: the ticket; --json: its record.
    ///
    /// Exit 3: no such ticket. Exit 4: no answer from the CI.
    ///
    /// Example: zh ticket read 58
    Read {
        /// The ticket's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Store a proposal for another repository of the CI as an open ticket
    /// there.
    ///
    /// The body is Markdown: its first line `# <title>`, then optional
    /// `Depends on:` and `Related:` lines, then the text. Stdout: `stored
    /// ticket #<n> of <repo>`; --json: {"number": <n>}.
    ///
    /// Exit 3: the checkout is no repository of the CI and has no onboarding
    /// request. Exit 4: no answer from the CI.
    ///
    /// Example: zh ticket propose --repo weida --body-file proposal.md
    #[command(group(ArgGroup::new("receiver").required(true).args(["repo", "path"])))]
    Propose {
        /// The receiving repository's name
        #[arg(long, value_name = "REPO", value_parser = name)]
        repo: Option<String>,

        /// The receiving project's checkout, instead of --repo
        #[arg(long, value_name = "DIR")]
        path: Option<String>,

        /// The file with the ticket's text; - reads stdin
        #[arg(long, value_name = "FILE")]
        body_file: PathBuf,

        /// A label selector of a machine the work needs, one per machine,
        /// the first hosts the session; for example os=windows
        #[arg(long = "runs-on", value_name = "SELECTOR")]
        runs_on: Vec<String>,
    },
    /// Ask for a project the CI does not build to join it.
    ///
    /// The owner approves the request in the editor; then the CI adds its
    /// bot and webhook on the forge, registers the repository and starts its
    /// first push pipeline. Stdout: the request's number; --json: {"number":
    /// <n>}.
    ///
    /// Exit 4: no answer from the CI.
    ///
    /// Example: zh ticket onboard --name griasdi --path . --body-file onboard.md --grant 'DEPLOY_KEY=push main'
    #[command(group(ArgGroup::new("project").required(true).args(["path", "url"])))]
    Onboard {
        /// The repository name in ci.toml, [a-z0-9][a-z0-9-]*
        #[arg(long, value_name = "NAME", value_parser = name)]
        name: String,

        /// The joining project's checkout; its origin names it
        #[arg(long, value_name = "DIR")]
        path: Option<String>,

        /// The joining project's forge url, instead of --path
        #[arg(long, value_name = "URL")]
        url: Option<String>,

        /// The file with the request's text, starting with `# <title>`; -
        /// reads stdin
        #[arg(long, value_name = "FILE")]
        body_file: PathBuf,

        /// The default branch [default: main]
        #[arg(long, value_name = "BRANCH")]
        default_branch: Option<String>,

        /// A secret and the event patterns it is released to, as ci.toml's
        /// grants
        #[arg(long = "grant", value_name = "NAME=EVENT[,EVENT..]", value_parser = grant)]
        grants: Vec<(String, Vec<String>)>,

        /// A host prerequisite the owner sets up by hand, one line each
        #[arg(long = "prerequisite", value_name = "TEXT")]
        prerequisites: Vec<String>,
    },
    /// Mark the ticket this session executed as done, with its final report.
    ///
    /// The ticket must be in progress; the tickets its plan includes close
    /// with it. Stdout: `ticket #<n> of <repo> is done`; --json: {}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh ticket done 58 --report-file report.md
    Done {
        /// The ticket's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        /// The file with the session's final report in Markdown; - reads
        /// stdin
        #[arg(long, value_name = "FILE")]
        report_file: PathBuf,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Ask the CI's advice model what to do with a ticket now.
    ///
    /// It suggests keep, dismiss, merge, plan or rewrite with a reason, kept
    /// on the ticket until it changes. Stdout: the suggestion; --json:
    /// {"doc": ...}.
    ///
    /// Exit 3: no such ticket. Exit 4: no answer from the CI or its model.
    ///
    /// Example: zh ticket reevaluate 58
    Reevaluate {
        /// The ticket's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Store a plan for review, on a ticket or as a new one.
    ///
    /// The plan's first heading titles it, and its `Includes:` and `Runs
    /// on:` lines are read. Stdout: `stored the plan as ticket #<n> of <repo>
    /// for review`; --json: {"repo": "<repo>", "number": <n>}.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh ticket write-plan plan.md --ticket 58
    WritePlan {
        /// The plan in Markdown; - reads stdin
        file: PathBuf,

        /// The ticket a plan session works on [default: a new ticket]
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        ticket: Option<u64>,

        /// The omp session file a Refine resumes, kept with the runner of
        /// ZEUGHAUS_RUNNER
        #[arg(long, value_name = "FILE")]
        omp_session: Option<PathBuf>,

        #[command(flatten)]
        repo: RepoArg,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum SessionCommand {
    /// Describe an agent session, the runners around it and the other live
    /// sessions.
    ///
    /// Stdout: the session, the machines it reaches, the other live sessions
    /// and the runners; --json: {"session": ..., "runners": [...], "others":
    /// [...]}.
    ///
    /// Exit 4: no answer from the CI.
    ///
    /// Example: zh session show 38
    Show {
        /// The session's number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        id: u64,
    },
    /// Open a plan session without a ticket; its plan becomes a new ticket.
    ///
    /// Stdout: the new session as `zh session show` prints it; --json: as
    /// there.
    ///
    /// Exit 3: no --repo and the checkout is no repository of the CI. Exit
    /// 4: no answer from the CI.
    ///
    /// Example: zh session open --runner tuco-pc-hannes
    Open {
        /// The runner to open it on [default: one the CI picks]
        #[arg(long, value_name = "RUNNER", value_parser = name)]
        runner: Option<String>,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Run omp in plan mode in the plan clone; a worker starts it in a
    /// terminal.
    ///
    /// Brings the plan clone to the default branch and plans ticket N when
    /// one is named, resuming the omp session FILE after a Refine. Stdout:
    /// omp's terminal; progress on stderr. No --json.
    ///
    /// Exit: omp's code. Exit 4: no answer from the CI.
    ///
    /// Example: zh session plan zeughaus --branch main --origin git.doodleshnookie.net/tuco86/zeughaus --ticket 58
    Plan {
        /// The repository's name
        #[arg(value_parser = name)]
        repo: String,

        /// The default branch
        #[arg(long, value_name = "BRANCH")]
        branch: String,

        /// The origin as host/owner/name
        #[arg(long, value_name = "ORIGIN")]
        origin: String,

        /// The ticket to plan
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        ticket: Option<u64>,

        /// The omp session file to resume with the user's review
        #[arg(long, value_name = "FILE", requires = "ticket")]
        resume: Option<PathBuf>,
    },
    /// Run omp on a ticket's plan in the master clone until the ticket is no
    /// longer in progress; a worker starts it in a terminal.
    ///
    /// Resumes the ticket's omp session after each exit. Stdout: omp's
    /// terminal; progress on stderr. No --json.
    ///
    /// Exit 1: the clone holds work it cannot resume, or omp ended three
    /// times within a minute of its start. Exit 4: no answer from the CI.
    ///
    /// Example: zh session master zeughaus --ticket 58 --branch main --origin git.doodleshnookie.net/tuco86/zeughaus
    Master {
        /// The repository's name
        #[arg(value_parser = name)]
        repo: String,

        /// The ticket whose plan to execute
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        ticket: u64,

        /// The default branch
        #[arg(long, value_name = "BRANCH")]
        branch: String,

        /// The origin as host/owner/name
        #[arg(long, value_name = "ORIGIN")]
        origin: String,
    },
    /// Open the user's shell in the work checkout of a project, cloning it
    /// first when it is missing.
    ///
    /// Replaces itself with $SHELL in ~/work/<origin>, or in ~/work when the
    /// clone failed. No --json.
    ///
    /// Exit 1: the shell cannot be started.
    ///
    /// Example: zh session work git.doodleshnookie.net/tuco86/weida
    Work {
        /// The origin as host/owner/name
        origin: String,

        /// The branch to check out in a new clone
        #[arg(long, value_name = "BRANCH", default_value = "main")]
        branch: String,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum ClaimCommand {
    /// Take a ticket or pipeline for this terminal, or say who holds it.
    ///
    /// Needs a zeughaus terminal (ZEUGHAUS_RUNNER, ZEUGHAUS_TERMINAL); a
    /// claim lives while it is renewed within 300 s. Stdout: `claimed
    /// <subject>` or `<subject> is held by <holder>`; --json: {"ours":
    /// <bool>, "claim": ..., "text": "..."}.
    ///
    /// Exit 1: not in a zeughaus terminal. Exit 4: no answer from the CI.
    ///
    /// Example: zh claim take pipeline 269
    Take {
        /// What to take
        #[arg(value_enum)]
        kind: ClaimKind,

        /// Its number
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        number: u64,

        #[command(flatten)]
        repo: RepoArg,
    },
    /// Renew every claim of this terminal.
    ///
    /// Stdout: `renewed`; --json: {}.
    ///
    /// Exit 1: not in a zeughaus terminal. Exit 4: no answer from the CI.
    ///
    /// Example: zh claim renew
    Renew,
    /// Release one claim of this terminal, or all of them.
    ///
    /// Stdout: `released`; --json: {}.
    ///
    /// Exit 1: not in a zeughaus terminal. Exit 4: no answer from the CI.
    ///
    /// Example: zh claim release ticket 58
    Release {
        /// What to release [default: every claim of this terminal]
        #[arg(value_enum, requires = "number")]
        kind: Option<ClaimKind>,

        /// Its number
        #[arg(value_parser = clap::value_parser!(u64).range(1..), requires = "kind")]
        number: Option<u64>,

        #[command(flatten)]
        repo: RepoArg,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum AskCommand {
    /// Post questions for this terminal and wait until an editor answers.
    ///
    /// FILE holds {"repo", "doc", "questions"}, omp's ask parameters. It
    /// waits without a limit; kill it when the terminal answers first.
    /// Stdout: one line per answer, `<id>: <choices>`; --json: {"replies":
    /// [...]}.
    ///
    /// Exit 1: not in a zeughaus terminal. Exit 4: no answer from the CI.
    ///
    /// Example: zh ask post questions.json
    Post {
        /// The questions as JSON
        file: PathBuf,
    },
    /// Drop this terminal's open questions.
    ///
    /// Stdout: `closed`; --json: {}.
    ///
    /// Exit 1: not in a zeughaus terminal. Exit 4: no answer from the CI.
    ///
    /// Example: zh ask close
    Close,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum ClaudeCommand {
    /// Sign the CI in to Claude through this machine's browser.
    ///
    /// Opens claude.ai and takes the redirect on localhost:54545; the CI
    /// keeps and renews the token. Stdout: the account signed in; progress
    /// on stderr. No --json.
    ///
    /// Exit 1: the sign-in failed or the browser did not come back within 10
    /// minutes. Exit 4: no answer from the CI.
    ///
    /// Example: zh claude login
    Login {
        /// Print the address instead of opening a browser
        #[arg(long)]
        no_browser: bool,
    },
    /// Say where the CI's Claude sign-in stands.
    ///
    /// Stdout: the account and when the sign-in and the token end, or
    /// `signed out`; --json: {"overview": ...}, the CI's overview.
    ///
    /// Exit 4: no answer from the CI.
    ///
    /// Example: zh claude status
    Status,
    /// Print the CI's current Claude access token.
    ///
    /// Stdout: the token without a line end, for omp's models.yml; --json:
    /// {"token": "..."}.
    ///
    /// Exit 1: the CI is signed out. Exit 4: no answer from the CI.
    ///
    /// Example: zh claude token
    Token,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum SecretCommand {
    /// List the names of this terminal's secrets.
    ///
    /// A zeughaus terminal reads its documents (ZEUGHAUS_SECRET_DOCUMENTS)
    /// with its own token; elsewhere the documents of the checkout at the
    /// working directory, or zeughaus/shell, as your user. Stdout: one line
    /// per name, `<NAME> <document>`, sorted by name, the document the one
    /// whose value wins; --json: [{"name": "...", "document": "..."}].
    ///
    /// Exit 3: none. Exit 4: no token, or no document readable.
    ///
    /// Example: zh secret list
    List,
    /// Print the value of one secret.
    ///
    /// Only inside the command that needs it: a value printed where an
    /// agent reads it has to be rotated. Stdout: the value alone, without a
    /// line end; --json: {"name", "document", "value"}.
    ///
    /// Exit 3: the name is in none of the documents. Exit 4: no token, or no
    /// document readable.
    ///
    /// Example: cargo publish --token "$(zh secret get CRATES_IO_TOKEN)"
    Get {
        /// The secret's name
        #[arg(value_parser = env_name)]
        name: String,

        /// Read it from this document only [default: the first that has it]
        #[arg(long, value_name = "DOCUMENT")]
        document: Option<String>,
    },
    /// Run a command with secrets in its environment.
    ///
    /// Each NAME is set under its own name, NAME=VAR sets it as VAR; --all
    /// sets every name `list` shows that is a valid environment name,
    /// before the named ones. No --json.
    ///
    /// Exit codes: COMMAND's own; 3 and 4 as `get` before COMMAND starts.
    ///
    /// Example: zh secret exec FORGEJO_NPM_TOKEN=NPM_TOKEN -- npm publish
    Exec {
        /// Set every secret under its own name
        #[arg(long)]
        all: bool,

        /// NAME or NAME=VAR
        #[arg(value_parser = binding, value_name = "NAME[=VAR]")]
        names: Vec<String>,

        /// The command and its arguments, after --
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Store a secret, its value read from stdin.
    ///
    /// One trailing line end is stripped; a value over several lines is
    /// refused (store it as base64 -w0). Writes act as your user, through
    /// the AppRole files get-secret uses. Stdout: `<NAME> set in <document>
    /// (version <n>)`; --json: {"name", "document", "version"}.
    ///
    /// Exit 4: no answer from OpenBao, or it refused.
    ///
    /// Example: read -rs v && printf %s "$v" | zh secret set NPM_TOKEN; unset v
    Set {
        /// The secret's name
        #[arg(value_parser = env_name)]
        name: String,

        /// The document to store it in [default: the terminal's first]
        #[arg(long, value_name = "DOCUMENT")]
        document: Option<String>,
    },
    /// Delete a secret from a document.
    ///
    /// Writes act as your user. Stdout: `<NAME> deleted from <document>
    /// (version <n>)`; --json: {"name", "document", "version"}.
    ///
    /// Exit 3: the name is not in that document. Exit 4: no answer from
    /// OpenBao, or it refused.
    ///
    /// Example: zh secret delete NPM_TOKEN
    Delete {
        /// The secret's name
        #[arg(value_parser = env_name)]
        name: String,

        /// The document to delete it from [default: the terminal's first]
        #[arg(long, value_name = "DOCUMENT")]
        document: Option<String>,
    },
}

/// What a claim is on.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimKind {
    Ticket,
    Pipeline,
}

/// What `pipeline run` queues.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Push,
    Nightly,
}

impl Event {
    pub fn name(self) -> &'static str {
        match self {
            Event::Push => "push",
            Event::Nightly => "nightly",
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnOff {
    On,
    Off,
}

fn non_empty(text: &str) -> Result<String, String> {
    if text.is_empty() {
        Err("must not be empty".to_owned())
    } else {
        Ok(text.to_owned())
    }
}

/// A repository, job or runner name: lowercase letters, digits and `-`.
fn name(text: &str) -> Result<String, String> {
    if valid_name(text) {
        Ok(text.to_owned())
    } else {
        Err("a name is lowercase letters, digits and -".to_owned())
    }
}

fn sha(text: &str) -> Result<String, String> {
    if crate::ci::is_sha_prefix(text) {
        Ok(text.to_owned())
    } else {
        Err("the start of a commit id is 4 to 40 hex digits".to_owned())
    }
}

/// `NAME=EVENT[,EVENT..]`: a secret and the event patterns it is released
/// to.
fn grant(text: &str) -> Result<(String, Vec<String>), String> {
    let wrong = || "a grant is NAME=EVENT[,EVENT..]".to_owned();
    let (secret, events) = text.split_once('=').ok_or_else(wrong)?;
    let events: Vec<String> = events
        .split(',')
        .map(str::trim)
        .filter(|event| !event.is_empty())
        .map(str::to_owned)
        .collect();
    if secret.trim().is_empty() || events.is_empty() {
        return Err(wrong());
    }
    Ok((secret.trim().to_owned(), events))
}

/// An environment variable's name: `[A-Za-z_][A-Za-z0-9_]*`.
fn env_name(text: &str) -> Result<String, String> {
    if crate::secret::is_env_name(text) {
        Ok(text.to_owned())
    } else {
        Err("a secret's name is letters, digits and _, not starting with a digit".to_owned())
    }
}

/// `NAME` or `NAME=VAR`: a secret and the variable it is set as.
fn binding(text: &str) -> Result<String, String> {
    let (name, var) = crate::secret::split_binding(text);
    env_name(name)?;
    env_name(var)?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("zh").chain(args.iter().copied()))
            .unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn command(args: &[&str]) -> Command {
        parse(args).command.expect("a command")
    }

    fn refused(args: &[&str]) -> clap::Error {
        Cli::try_parse_from(std::iter::once("zh").chain(args.iter().copied()))
            .expect_err(&format!("{args:?} parses"))
    }

    fn repo(name: &str) -> RepoArg {
        RepoArg {
            repo: Some(name.to_owned()),
        }
    }

    fn here() -> RepoArg {
        RepoArg::default()
    }

    fn on(host: &str) -> HostArgs {
        HostArgs {
            host: Some(host.to_owned()),
            user: None,
        }
    }

    #[test]
    fn the_command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn global_options_stand_anywhere() {
        let cli = parse(&[
            "pipeline",
            "list",
            "--json",
            "--state-dir",
            "/s",
            "--ci",
            "weida://x/",
        ]);
        assert!(cli.json);
        assert_eq!(cli.state_dir, Some(PathBuf::from("/s")));
        assert_eq!(cli.ci.as_deref(), Some("weida://x/"));
        assert!(parse(&["--version"]).version);
        assert!(parse(&["-V"]).version);
    }

    #[test]
    fn host_commands_parse() {
        assert_eq!(
            command(&["host", "list"]),
            Command::Host {
                command: HostCommand::List
            }
        );
        assert_eq!(
            command(&["term", "list", "--host", "home-b"]),
            Command::Term {
                command: TermCommand::List { on: on("home-b") }
            }
        );
        assert_eq!(
            command(&["term", "read", "3", "--rows", "40"]),
            Command::Term {
                command: TermCommand::Read {
                    terminal: Some(3),
                    archived: None,
                    rows: 40,
                    on: HostArgs::default(),
                }
            }
        );
        assert_eq!(
            command(&["term", "read", "--archived", "session-3"]),
            Command::Term {
                command: TermCommand::Read {
                    terminal: None,
                    archived: Some("session-3".to_owned()),
                    rows: 0,
                    on: HostArgs::default(),
                }
            }
        );
        assert_eq!(
            command(&["term", "send", "3", "ls -la", "--user", "zeughaus"]),
            Command::Term {
                command: TermCommand::Send {
                    terminal: 3,
                    text: "ls -la".to_owned(),
                    on: HostArgs {
                        host: None,
                        user: Some("zeughaus".to_owned()),
                    },
                }
            }
        );
        assert_eq!(
            command(&["term", "open"]),
            Command::Term {
                command: TermCommand::Open {
                    on: HostArgs::default()
                }
            }
        );
        assert_eq!(
            command(&["node", "trigger", "7", "{\"ref\":\"main\"}"]),
            Command::Node {
                command: NodeCommand::Trigger {
                    node: 7,
                    payload: Some("{\"ref\":\"main\"}".to_owned()),
                    on: HostArgs::default(),
                }
            }
        );
        assert_eq!(
            command(&["worker", "hold", "off"]),
            Command::Worker {
                command: WorkerCommand::Hold {
                    state: OnOff::Off,
                    on: HostArgs::default(),
                }
            }
        );
        assert_eq!(
            command(&["maintenance", "list"]),
            Command::Maintenance {
                command: MaintenanceCommand::List
            }
        );
        assert_eq!(
            command(&["checkout", "tidy", "--dry-run"]),
            Command::Checkout {
                command: CheckoutCommand::Tidy { dry_run: true }
            }
        );
        assert_eq!(
            command(&["checkout", "list"]),
            Command::Checkout {
                command: CheckoutCommand::List
            }
        );
    }

    #[test]
    fn a_text_to_type_may_start_with_a_dash() {
        for args in [
            &["term", "send", "3", "--", "-n"][..],
            &["term", "send", "3", "-n"][..],
        ] {
            match command(args) {
                Command::Term {
                    command: TermCommand::Send { terminal, text, .. },
                } => {
                    assert_eq!((terminal, text.as_str()), (3, "-n"), "{args:?}");
                }
                other => panic!("{args:?}: {other:?}"),
            }
        }
        match command(&["node", "trigger", "7", "-1"]) {
            Command::Node {
                command: NodeCommand::Trigger { payload, .. },
            } => assert_eq!(payload.as_deref(), Some("-1")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn host_commands_refuse_what_does_not_fit() {
        for args in [
            &["term", "read"][..],
            &["term", "read", "3", "--archived", "session-3"][..],
            &["term", "read", "--archived", "session-3", "--host", "x"][..],
            &["term", "read", "x"][..],
            &["term", "send", "3"][..],
            &["term", "list", "--host", ""][..],
            &["node", "trigger", "seven"][..],
            &["worker", "hold", "maybe"][..],
        ] {
            refused(args);
        }
    }

    #[test]
    fn ci_commands_parse() {
        assert_eq!(
            command(&["ci", "status"]),
            Command::Ci {
                command: CiCommand::Status
            }
        );
        assert_eq!(
            command(&["repo", "show", "/work/x"]),
            Command::Repo {
                command: RepoCommand::Show {
                    path: Some("/work/x".to_owned())
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "list", "--channel", "dev", "--limit", "5"]),
            Command::Pipeline {
                command: PipelineCommand::List {
                    channel: Some("dev".to_owned()),
                    limit: Some(5),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "show", "7", "--repo", "demo"]),
            Command::Pipeline {
                command: PipelineCommand::Show {
                    number: 7,
                    repo: repo("demo"),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "find", "3635DAD"]),
            Command::Pipeline {
                command: PipelineCommand::Find {
                    sha: "3635DAD".to_owned(),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "wait", "12", "--job", "build"]),
            Command::Pipeline {
                command: PipelineCommand::Wait {
                    number: Some(12),
                    sha: None,
                    job: Some("build".to_owned()),
                    expected_minutes: None,
                    limit_minutes: 240,
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&[
                "pipeline",
                "wait",
                "--sha",
                "deadbeef",
                "--expected-minutes",
                "30",
                "--limit-minutes",
                "60"
            ]),
            Command::Pipeline {
                command: PipelineCommand::Wait {
                    number: None,
                    sha: Some("deadbeef".to_owned()),
                    job: None,
                    expected_minutes: Some(30),
                    limit_minutes: 60,
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "timing", "7", "--job", "build", "--top", "3"]),
            Command::Pipeline {
                command: PipelineCommand::Timing {
                    number: 7,
                    job: Some("build".to_owned()),
                    top: Some(3),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "rerun", "7"]),
            Command::Pipeline {
                command: PipelineCommand::Rerun {
                    number: 7,
                    repo: here()
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "cancel", "7"]),
            Command::Pipeline {
                command: PipelineCommand::Cancel {
                    number: 7,
                    repo: here()
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "run", "nightly", "--repo", "weida"]),
            Command::Pipeline {
                command: PipelineCommand::Run {
                    event: Event::Nightly,
                    repo: repo("weida"),
                }
            }
        );
        assert_eq!(
            command(&["pipeline", "responsible", "12"]),
            Command::Pipeline {
                command: PipelineCommand::Responsible {
                    number: 12,
                    repo: here()
                }
            }
        );
        assert_eq!(
            command(&[
                "job",
                "log",
                "7",
                "build",
                "--lines",
                "-60",
                "--pattern",
                "-x",
                "--context",
                "2",
                "--timestamps"
            ]),
            Command::Job {
                command: JobCommand::Log {
                    number: 7,
                    job: "build".to_owned(),
                    tail: None,
                    lines: Some("-60".to_owned()),
                    pattern: Some("-x".to_owned()),
                    context: Some(2),
                    timestamps: true,
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&[
                "job",
                "run",
                "build-linux-amd64",
                "check-linux-amd64",
                "--path",
                ".",
                "--wait-seconds",
                "540"
            ]),
            Command::Job {
                command: JobCommand::Run {
                    jobs: vec![
                        "build-linux-amd64".to_owned(),
                        "check-linux-amd64".to_owned()
                    ],
                    path: Some(".".to_owned()),
                    wait_seconds: Some(540),
                    expected_minutes: None,
                }
            }
        );
        assert_eq!(
            command(&["state", "list", "--name", "corpus"]),
            Command::State {
                command: StateCommand::List {
                    name: Some("corpus".to_owned()),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["state", "get", "corpus", "--dir", "d", "--version", "3"]),
            Command::State {
                command: StateCommand::Get {
                    name: "corpus".to_owned(),
                    dir: "d".to_owned(),
                    version: Some(3),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["state", "delete", "corpus"]),
            Command::State {
                command: StateCommand::Delete {
                    name: "corpus".to_owned(),
                    version: None,
                    repo: here(),
                }
            }
        );
    }

    #[test]
    fn ticket_session_claim_and_ask_commands_parse() {
        assert_eq!(
            command(&["ticket", "list"]),
            Command::Ticket {
                command: TicketCommand::List { repo: here() }
            }
        );
        assert_eq!(
            command(&["ticket", "read", "3", "--repo", "demo"]),
            Command::Ticket {
                command: TicketCommand::Read {
                    number: 3,
                    repo: repo("demo"),
                }
            }
        );
        assert_eq!(
            command(&[
                "ticket",
                "propose",
                "--repo",
                "weida",
                "--body-file",
                "-",
                "--runs-on",
                "os=windows"
            ]),
            Command::Ticket {
                command: TicketCommand::Propose {
                    repo: Some("weida".to_owned()),
                    path: None,
                    body_file: PathBuf::from("-"),
                    runs_on: vec!["os=windows".to_owned()],
                }
            }
        );
        assert_eq!(
            command(&[
                "ticket",
                "onboard",
                "--name",
                "griasdi",
                "--url",
                "https://forge/x/griasdi",
                "--body-file",
                "f.md",
                "--grant",
                "DEPLOY_KEY=push main,tag v*",
                "--prerequisite",
                "a sudo rule"
            ]),
            Command::Ticket {
                command: TicketCommand::Onboard {
                    name: "griasdi".to_owned(),
                    path: None,
                    url: Some("https://forge/x/griasdi".to_owned()),
                    body_file: PathBuf::from("f.md"),
                    default_branch: None,
                    grants: vec![(
                        "DEPLOY_KEY".to_owned(),
                        vec!["push main".to_owned(), "tag v*".to_owned()]
                    )],
                    prerequisites: vec!["a sudo rule".to_owned()],
                }
            }
        );
        assert_eq!(
            command(&["ticket", "done", "3", "--report-file", "r.md"]),
            Command::Ticket {
                command: TicketCommand::Done {
                    number: 3,
                    report_file: PathBuf::from("r.md"),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["ticket", "reevaluate", "3"]),
            Command::Ticket {
                command: TicketCommand::Reevaluate {
                    number: 3,
                    repo: here()
                }
            }
        );
        assert_eq!(
            command(&[
                "ticket",
                "write-plan",
                "p.md",
                "--ticket",
                "4",
                "--omp-session",
                "/s/1.jsonl"
            ]),
            Command::Ticket {
                command: TicketCommand::WritePlan {
                    file: PathBuf::from("p.md"),
                    ticket: Some(4),
                    omp_session: Some(PathBuf::from("/s/1.jsonl")),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["session", "show", "38"]),
            Command::Session {
                command: SessionCommand::Show { id: 38 }
            }
        );
        assert_eq!(
            command(&[
                "session",
                "open",
                "--runner",
                "home-a-hannes",
                "--repo",
                "sim"
            ]),
            Command::Session {
                command: SessionCommand::Open {
                    runner: Some("home-a-hannes".to_owned()),
                    repo: repo("sim"),
                }
            }
        );
        assert_eq!(
            command(&[
                "session",
                "plan",
                "demo",
                "--branch",
                "main",
                "--origin",
                "h/o/demo",
                "--ticket",
                "29",
                "--resume",
                "/s/a.jsonl"
            ]),
            Command::Session {
                command: SessionCommand::Plan {
                    repo: "demo".to_owned(),
                    branch: "main".to_owned(),
                    origin: "h/o/demo".to_owned(),
                    ticket: Some(29),
                    resume: Some(PathBuf::from("/s/a.jsonl")),
                }
            }
        );
        assert_eq!(
            command(&[
                "session", "master", "demo", "--ticket", "4", "--branch", "main", "--origin",
                "h/o/demo"
            ]),
            Command::Session {
                command: SessionCommand::Master {
                    repo: "demo".to_owned(),
                    ticket: 4,
                    branch: "main".to_owned(),
                    origin: "h/o/demo".to_owned(),
                }
            }
        );
        assert_eq!(
            command(&["session", "work", "h/o/r"]),
            Command::Session {
                command: SessionCommand::Work {
                    origin: "h/o/r".to_owned(),
                    branch: "main".to_owned(),
                }
            }
        );
        assert_eq!(
            command(&["claim", "take", "ticket", "3"]),
            Command::Claim {
                command: ClaimCommand::Take {
                    kind: ClaimKind::Ticket,
                    number: 3,
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["claim", "renew"]),
            Command::Claim {
                command: ClaimCommand::Renew
            }
        );
        assert_eq!(
            command(&["claim", "release"]),
            Command::Claim {
                command: ClaimCommand::Release {
                    kind: None,
                    number: None,
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["claim", "release", "pipeline", "12"]),
            Command::Claim {
                command: ClaimCommand::Release {
                    kind: Some(ClaimKind::Pipeline),
                    number: Some(12),
                    repo: here(),
                }
            }
        );
        assert_eq!(
            command(&["ask", "post", "q.json"]),
            Command::Ask {
                command: AskCommand::Post {
                    file: PathBuf::from("q.json")
                }
            }
        );
        assert_eq!(
            command(&["ask", "close"]),
            Command::Ask {
                command: AskCommand::Close
            }
        );
        assert_eq!(
            command(&["claude", "login", "--no-browser"]),
            Command::Claude {
                command: ClaudeCommand::Login { no_browser: true }
            }
        );
        assert_eq!(
            command(&["claude", "status"]),
            Command::Claude {
                command: ClaudeCommand::Status
            }
        );
        assert_eq!(
            command(&["claude", "token"]),
            Command::Claude {
                command: ClaudeCommand::Token
            }
        );
        assert_eq!(command(&["version"]), Command::Version);
    }

    #[test]
    fn release_commands_parse() {
        assert_eq!(
            command(&["release", "keygen", "key.hex"]),
            Command::Release {
                command: release::Command::Keygen {
                    file: PathBuf::from("key.hex")
                }
            }
        );
        assert_eq!(
            command(&["release", "stamp", "7", "a", "-b"]),
            Command::Release {
                command: release::Command::Stamp {
                    build: 7,
                    files: vec![PathBuf::from("a"), PathBuf::from("-b")],
                }
            }
        );
        assert_eq!(
            command(&["release", "verify", "dir"]),
            Command::Release {
                command: release::Command::Verify {
                    dir: PathBuf::from("dir")
                }
            }
        );
        assert!(matches!(
            command(&[
                "release",
                "bundle",
                "--channel",
                "dev",
                "--build",
                "7",
                "--sha",
                "abc",
                "--version",
                "0.0.0",
                "--out",
                "out",
                "a.tar.gz",
                "b.zip",
            ]),
            Command::Release {
                command: release::Command::Bundle(_)
            }
        ));
    }

    #[test]
    fn ci_commands_refuse_what_does_not_fit() {
        let missing = refused(&["pipeline", "show"]);
        assert_eq!(missing.kind(), ErrorKind::MissingRequiredArgument);
        assert_eq!(missing.exit_code(), 2);
        for args in [
            &["pipeline", "show", "0"][..],
            &["pipeline", "find", "xyz1"][..],
            &["pipeline", "find", "abc"][..],
            &["pipeline", "wait", "12", "--sha", "abcd"][..],
            &["pipeline", "wait", "12", "--job", "Bad"][..],
            &["pipeline", "wait", "12", "--expected-minutes", "0"][..],
            &["pipeline", "timing", "7", "--top", "3"][..],
            &["pipeline", "run", "tag"][..],
            &["job", "log", "7", "build", "--tail", "5", "--lines", "1-2"][..],
            &["job", "log", "7", "build", "--tail", "5", "--pattern", "x"][..],
            &["job", "log", "7", "build", "--context", "2"][..],
            &["job", "run"][..],
            &["ticket", "propose", "--body-file", "f"][..],
            &[
                "ticket",
                "propose",
                "--repo",
                "a",
                "--path",
                "p",
                "--body-file",
                "f",
            ][..],
            &["ticket", "onboard", "--name", "x", "--body-file", "f"][..],
            &[
                "ticket",
                "onboard",
                "--name",
                "x",
                "--url",
                "u",
                "--body-file",
                "f",
                "--grant",
                "K",
            ][..],
            &["ticket", "write-plan", "p.md", "--ticket", "0"][..],
            &["session", "plan", "demo", "--branch", "main"][..],
            &[
                "session", "plan", "../x", "--branch", "main", "--origin", "o",
            ][..],
            &[
                "session", "plan", "demo", "--branch", "m", "--origin", "o", "--resume", "f",
            ][..],
            &[
                "session", "master", "demo", "--branch", "main", "--origin", "o",
            ][..],
            &["claim", "take", "plan", "3"][..],
            &["claim", "release", "ticket"][..],
            &["release", "stamp", "7"][..],
            &["release", "bundle", "--channel", "dev", "a.zip"][..],
            &["mcp"][..],
        ] {
            let error = refused(args);
            assert_eq!(error.exit_code(), 2, "{args:?}: {error}");
        }
    }

    #[test]
    fn secret_commands_parse() {
        assert_eq!(
            command(&["secret", "get", "X"]),
            Command::Secret {
                command: SecretCommand::Get {
                    name: "X".into(),
                    document: None
                }
            }
        );
        assert_eq!(
            command(&["secret", "exec", "A", "B=C", "--", "npm", "publish"]),
            Command::Secret {
                command: SecretCommand::Exec {
                    all: false,
                    names: vec!["A".into(), "B=C".into()],
                    command: vec!["npm".into(), "publish".into()],
                }
            }
        );
        assert_eq!(
            command(&["secret", "exec", "--all", "--", "env"]),
            Command::Secret {
                command: SecretCommand::Exec {
                    all: true,
                    names: Vec::new(),
                    command: vec!["env".into()],
                }
            }
        );
        assert_eq!(
            command(&["secret", "set", "X", "--document", "zeughaus/shell"]),
            Command::Secret {
                command: SecretCommand::Set {
                    name: "X".into(),
                    document: Some("zeughaus/shell".into())
                }
            }
        );
        for args in [
            &["secret", "exec", "A"][..],
            &["secret", "get", "1X"][..],
            &["secret", "exec", "A=1B", "--", "env"][..],
        ] {
            let error = refused(args);
            assert_eq!(error.exit_code(), 2, "{args:?}: {error}");
        }
    }
}

# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `zeughausd`, the host daemon (`zeughausd serve`). One per host, it holds
  the host key, routes every exchange to the host's processes, keeps each
  user's workspace and activity, and starts each user's worker
  (`zeughausd worker`: graphs, jobs, maintenance, CI assignments, agent
  sessions) and one shim per terminal (`zeughausd shim`) as that user. As
  root it serves every user its `zeughausd.toml` maps (`[[allow]]` client
  keys with `control` or `view` access, `[[ci]]` with the users a CI may
  run as), on systemd each worker and shim in the user's own manager; on
  Windows the service `zeughausd` (LocalSystem, `install windows`) does the
  same, logging each user on without a password (S4U, the right "Log on as
  a batch job"); otherwise, and as root with `serve --user-mode`, it
  serves the user it runs as. Clients on the machine find it through
  `local.json` in its state directory.

- Terminals record with kraxn. A shim holds the PTY and the terminal's log
  in memory, outlives restarts of the daemon and the worker, and serves
  viewers and replicas; the editor draws terminals with `iced_kraxn`. The
  first viewer with control access holds the lease, `Ctrl+Shift+T` takes
  it.

- Routed exchanges (`zeughaus-route`). A host that cannot be dialled parks
  exchanges at a CI, which forwards editors to it. The editor and
  `zh` take this machine's socket, else a direct dial of the
  host's announced addresses and `remotes`, else a CI, and try the direct
  route again every 60 s.

- CI: an archive of logs. The CI follows the terminal of every job and
  agent session it starts into `log/` beside the job's record (sessions:
  `ci/sessions/<id>/log/`) and shows them read-only to editors. A running
  job's transcript follows its output; a copy the CI cannot replay for an
  editor is joined at the job's terminal through its host.

- `zh` (crate `zeughaus-cli`), the command line beside the daemon: a
  person's and a script's commands on hosts, their terminals and workers,
  the CI and its tickets, the agent sessions and work shells, and release
  bundles; `zh host list` prints every host with its route, and `zh term
  list|read|send|open` drive a host's terminals from a script.

- `zeughausd install system`: a root daemon with the unit
  `/etc/systemd/system/zeughausd.service`, the binaries in
  `/usr/local/bin` and linger for every mapped user; a workstation is set
  up by `deploy/setup-system.sh`.

- `sim/`: the whole stack on podman machines behind NAT, checked by the
  scenarios of `sim/run.sh <scenario>|all`.

- Nightly repair. A repository with `nightly_repair = true` in `ci.toml`
  gets a round of tickets that run through when its nightly fails: one per
  platform the failed jobs ran on, placed there (`Runs on:
  os=<os>,arch=<arch>`) when a session host has it, else on their runner
  or anywhere, with the failures' causes and excerpts and the steps to
  repair them; jobs that failed the same way on several platforms share
  one ticket. A last, unplaced ticket depends on them and queues the
  nightly again. No round is filed while one is open, and none after three
  rounds without a nightly that succeeded (an alert says so).

- A ticket keeps the final report of the master that executed it.
  `plan_done` requires a `report` (Markdown, up to 64 KiB) and the master's
  instructions ask for it; the CI stores it on the ticket as it marks it
  done. A master that stops with its ticket still in progress leaves its
  last assistant text from its omp transcript there, marked as such.
  `doc_read` and `zh ticket read` show it after the
  plan, and the ticket popout opens on a `Report` tab. The enlist protocol
  is at major 14: runners and the CI refuse each other until both run it.

- Back and Forward in the editor. Every change of what the window shows
  (a tab, the Overview, a Board, a channel, a job's transcript, the ticket
  popout over any of them) is a place in an undo tree: the mouse's thumb
  buttons, the arrows at the titlebar's right and "Navigate / Back" and
  "Navigate / Forward" in the palette walk it, a new place after a Back
  branches off without losing the old way forward, and the History button
  beside them draws the tree as a git-style graph whose rows jump there.
  Closed tabs and views are skipped and shown as closed; the tree survives
  the editor's restart. `zeughaus ctl S click X Y back|forward` presses the
  thumb buttons of a headless editor.

- Ticket references in omp. The omp plugin (0.13.0) draws `#12`
  and `#weida-12` in replies as `zeughaus-ticket:` links once omp's
  extension reply renderers are on; picking one in a zeughaus terminal
  sets the user variable `zeughaus_show`, which the runner passes on as an
  ordered terminal event, and the editor that drives the terminal opens
  the ticket's popout. Commits of a session that works on a ticket (a
  master's, or a plan executed from omp's own review that includes
  tickets) get `Ticket: <repo>#<n>` and `Omp-Session: <id>` trailers.

- Agents' questions and plan reviews in the editor. In a zeughaus terminal
  the omp plugin (0.14.0) shadows omp's `ask`: the dialog stays open in the
  terminal while `zh ask post <file>` posts the same questions
  to the CI, which keeps them in memory while the asking process polls them
  within 30 s. The editor shows an open ask in Needs you (beside the
  agent's terminal when it has a row) and in the popout of the ticket the
  session works on, with its options, an answer of the user's own and
  `Send`; the first answer, from the terminal or an editor, goes to the
  agent and closes the other (`zh ask close`). omp's plan review in a
  user's session whose checkout the CI builds stores the plan as a ticket
  in review and ends the session, as `submit_plan` does in plan sessions;
  the review happens in the popout and Refine resumes the session.

- Comments and a re-evaluation on tickets. Any ticket, done and dismissed
  ones too, takes comments (`<user>@<host>` and time, written in the
  popout, at most 100 of 8 KiB each); the next plan session's brief and a
  resumed Refine carry them, and `doc_read` / `zh ticket read` show them.
  `Re-evaluate` in the popout of an open, ready, reviewed or approved
  ticket asks the CI's `[advice]` model with its Claude sign-in what to do
  with it now (keep, dismiss, merge into #n, plan now, or rewrite, with a
  reason), from its text, comments and links, the repository's other
  unfinished tickets and the recent commits of its default branch. The
  answer stays on the ticket until its state, text or plan changes; a
  rewrite offers `Edit with this text`. `zh ticket reevaluate <n>` asks
  from a script. The CI answers `/ci` requests
  concurrently, so a model call holds up no other question.

- Following an upstream pipeline's end: a job header's `on = ["done main
  of weida"]` runs once a push pipeline of weida's `main` has ended
  (succeeded, failed or cancelled) while its commit is still the branch's
  head. The follower's jobs see `CI_UPSTREAM_PIPELINE` (the upstream
  pipeline's number) and `CI_UPSTREAM_RESULTS`, the path of a JSON file
  with one `{"job", "platform", "status", "duration_s"}` entry per upstream
  job. `zeughaus-ci plan done <ref> --of <repo>` shows what it selects;
  channels and grants take the pattern too. The results travel with the
  assignment; the enlist protocol is major 13. The omp plugin's skill
  (0.12.1) documents it.

- Masters resume their own interrupted omp session: each runs omp with the
  ticket's session directory (`<state-dir>/agents/<repo>/master-<n>`),
  records its ticket in the clone's `.git/zeughaus-master`, and resumes
  the ticket's newest session whenever one exists. omp exiting while the
  ticket is in progress is started again inside the session; a master
  killed or lost with its runner is requeued and taken back by the runner
  it ran on, past its cooldown. A clone holding work of another ticket, or
  work nobody recorded, refuses the master at once with the reason as a
  failed session, the ticket's note (shown on its Board card) and a notice,
  instead of waiting in a loop. The popout's Stop ends a master for good; a
  master that exits by itself leaves its ticket in progress with a note and
  a notice.

- Tickets: a proposal and its plan are one ticket with one number from
  proposal through planning, review and execution to done (`open`,
  `ready`, `planning`, `review`, `approved`, `in_progress`, `done`, or
  `dismissed`, or `merged` into the ticket whose plan includes it with an
  `Includes: #3, #5` line). Tickets link to each other (`depends on`,
  `related`); `Plan` releases a ticket and the CI opens its plan session by
  itself once the tickets it depends on are done, as it starts a master
  only then. The plan session ends with the omp plugin's `submit_plan`
  (0.9.0), which stores the plan on the ticket (`zh ticket
  write-plan`) with the session's file; omp's own review in the session is
  gone. A ticket opens in a popout over the workspace instead of the
  Board's side detail: its proposal (editable while open or ready), its
  plan in sections that are deleted or annotated, its links, sessions and
  state; Refine sends the review back and resumes the planning session on
  its runner (`omp --resume`). `New ticket` writes one from the Board. The
  CI migrates stored proposals and plans to tickets at its start, and a
  claim is on a `ticket`.

- Tickets are Markdown: the first line `# <title>`, then `Depends on:`
  (alias `Blocked by:`) and `Related:` lines with `#12` or, across
  repositories, `#weida-12`; the CI reads title and links from the text
  (`DocCreate` and `DocEdit` carry only the body, `DocLinks` is gone, and
  stored texts are migrated at its start). The popout edits a ticket in one
  Markdown box with the title and links read from it beside it, in every
  state but done, dismissed and merged, and pre-approves a ticket's plan
  (`DocAutoApprove`). A plan carries the work of another repository, or a
  later ticket of its own, in a section `## <repo> - <title> [#label]`
  whose link lines may name `#self` and other sections' labels:
  `zh ticket write-plan` refuses a section that does not resolve, approving the
  plan files each section as a ready ticket of its repository (`filed`),
  and the master's plan leaves those sections out. A ticket waits for its
  `depends on` targets in any repository (`waits_for`). The omp plugin
  (0.12.0) tells plan sessions about such sections; `proposal_write` and
  `onboard_request` take the title from the body's first line.

- The CI page: the CI leaves the tab bar for a chip in the status bar
  (`N need you`, `M working`) and a full-window page over the workspace.
  Its Overview lists what needs the user (agents that wait, plans to
  approve, failed channels and sessions) and what works, with the row's
  terminal docked beside the list; per CI the page has each repository's
  channels (a job's transcript docked beside the pipelines) and Plans
  (dense rows, an action bar with the primary action filled, the master's
  terminal docked under an in-progress plan; `a`, `r`, `p` and `j`/`k` on
  the keyboard), its Sessions and its Runners with each runner's activity.
  "CI / Open page" in the palette opens it too.
- A notice center after griasdi's replaces desktop notifications: the
  notices count in the colour of the worst on the status bar's attention
  chip, which opens them in a popout while the pointer is on it; each
  notice shows its age, a pinned one stays until it is dismissed or its
  cause resolves, the others go after 60 s.
  CI alerts, failed sessions, agents waiting for their user and terminal
  notifications (OSC 9/777) raise one, and a click on its title opens what
  it is about.
- Agent status: every omp in a zeughaus terminal reports its state
  (idle, working, waiting, asking, review, failed) through the zeughaus omp
  plugin (0.7.0) as the terminal user variable `zeughaus_agent`; the runner
  sends it with the terminal's activity and drops it when the omp process
  is gone, and the tab shows it as a glyph of the session's role (the
  user's own, a plan session, a master) in the state's colour.
- CI jobs, plan sessions and masters open in a locked group of their
  repository in the runner's tab bar section, instead of `Triggered`
  (jobs, plan sessions) or no tab at all (masters). A plan's `Open` brings
  its master's tab to the front.
- CI onboarding requests: a project the CI does not build files one with the
  agent tool `onboard_request` (the repository name, its origin, grants and
  host prerequisites); proposals can be stored against it at once. The
  pending repository has a Plans tab, where approving the request makes the
  CI add its bot as a collaborator and the push hook on Forgejo (with the
  owner token `[onboarding] admin_token`), store a generated webhook secret
  in OpenBao (the policy of `deploy/ci/openbao.sh` adds `patch`), register
  the repository as `ci/onboarded/<name>.toml` and queue its first push
  pipeline. A failed step returns the request to `open` with its note.
  `ci_repo` reports the setup (hook deliveries, the bot's push access,
  secrets, grants) and names a pending request; `ci_status` lists them.
- The CI reloads `[repos]` of `ci.toml` and `ci/onboarded/` on SIGHUP
  (`systemctl --user reload zeughaus-ci`) without a restart; any other
  change is refused until the next restart.
- Jobs request agent sessions: a job that leaves `agent-session.md` in
  `CI_OUTPUT` (at most 32 KiB of UTF-8, kept whatever its exit status) gets
  it filed as an approved plan with source `job.<job>` when its repository
  sets `agent_sessions = true` in `ci.toml`; the same body from the same job
  queues nothing while that plan is open, and manual runs file none. The
  job's note says what became of the request. The enlist protocol is
  major 12.
- Runners by name: a runner's `enlist.toml` may list `addresses` (the
  `ip:port` pairs its listener answers at, best first; by default the
  endpoint URL's address when it is a reachable IP), and its `Hello` carries
  them with its endpoint. `ci.toml` gives a runner `labels`, `sessions`
  (it may host agent sessions) and `ssh` (how a session reaches it). The
  CI's overview lists each runner's fingerprint, labels (`runner=`, `os=`,
  `arch=` plus the configured ones), addresses and `sessions`. The editor
  labels a runner's section by that name, and dials a runner only a CI
  announces as `<name>.runner.zeughaus`, which its own resolver answers
  from the announced addresses. The enlist protocol is major 10.
- Runner activity: every terminal a runner owns (shells, agent sessions, job
  runs, CI jobs, maintenance) is reported on the new `/activity` path and as
  `activity` events when it starts, exits and closes. A shell or session
  whose child exits closes by itself (`close_on_exit` in `zeughaus.toml`:
  `always` by default, `success` or `never`), and a closed one's output is
  archived under `runs/` with an `activity.json`; the palette's "Terminal /
  Reopen" opens it read-only (`ReplayRun`, mux protocol minor 1).
  Maintenance runs no longer open a tab.
- Agent sessions dispatched by the CI: a plan or proposal names the
  machines its work needs in a `Runs on: <selector>[; <selector>]` line
  (label selectors such as `os=macos` or `os=windows,arch=amd64`, the first
  hosting the session, the others reached over ssh), editable in the Plans
  tab. The CI starts a master session for each approved plan on a free
  runner with `sessions = true` that matches, one master per runner, so
  several plans run at once; `zh session master <repo> --ticket <n>`
  executes exactly one plan. Plan sessions are opened through the CI too
  (`CiRequest::OpenSession`), the Plans tab's `Master` button became `Pause
  queue`, and a running master shows where it runs with `Attach` and
  `Stop`. Sessions see `ZEUGHAUS_SESSION`, `ZEUGHAUS_RUNNER`, `ZEUGHAUS_CI`
  and `ZEUGHAUS_MACHINES`; `zh session show <id>` describes one
  and the omp plugin (0.5.0) adds it to the session's prompt. The runner's
  `/agent` path and `PlanClaim` are gone; the enlist protocol is major 11.
- Upstream pipelines: a job header's `on = ["push main of weida"]` follows
  another repository of `ci.toml`. When a push to weida's `main` is set up
  and is still the branch's head, the CI queues an `upstream` event for
  every repository whose default branch has such a job; its pipeline runs
  that repository's default-branch head with `CI_UPSTREAM_REPO`,
  `CI_UPSTREAM_REF` and `CI_UPSTREAM_SHA`. Upstream pushes queued behind a
  running follower pipeline collapse into one for the newest commit.
  Channels and grants take the same pattern, the fallback channel is
  `upstream`, and `zeughaus-ci check` and `plan push <ref> --of <repo>`
  know it.
- Job state: a job header's `state = ["fuzz-corpus"]` names stores the CI
  keeps for that job from one pipeline to the next, independent of
  workspaces, `clean` channels and runner budgets. The runner fills
  `$CI_STATE/<name>/` with the store's newest version before the job starts
  and saves the directory as the pipeline's version when it ends: on
  success, or after any end but a kill with `state_save = "always"`. A
  failed save fails the job; a manual run reads the stores and never saves.
  The CI keeps the 3 newest versions of each store under `ci/state/`, each
  at most `state_max_mb` of `ci.toml` (1024 by default), and a job on a
  Windows VM keeps none. The agent tools `ci_state`, `ci_state_get` and
  `ci_state_delete` (`zh state list|get|delete`) list, download and delete
  them; `ci_repo` and `zeughaus-ci check` show a job's stores.
  The enlist protocol is major 9: a CI and a runner refuse each other until
  both run it.
- Plans and proposals live in the CI, numbered per repository
  (`<state-dir>/ci/docs/<repo>/`). The agent tools `docs`, `doc_read`,
  `proposal_write` (a proposal for another repository of the CI instead of
  a `PROPOSAL-*.md`) and `plan_done` read and write them; `zh ticket
  read|write-plan` serve scripts, and `ci_repo` names open proposals and waiting
  plans. A CI section's repository group starts with a Plans tab: the
  documents by state, the selected one as Markdown, Approve, Reject,
  Requeue, Mark done, Dismiss and Delete, and the buttons `Plan session`
  and `Master`, which open `zh session plan` (omp in plan mode in a
  clean plan clone of the default branch) or
  `zh session master` (claims the approved plans one after another and
  runs omp on each in the master clone) in the own runner's `Triggered`
  group. The omp plugin (0.2.0) adds `/zeughaus save`, marks the proposals
  an executed plan names as planned, and ends a master's session once its
  plan is done.
- An open proposal in the Plans tab has a `Plan` button: it opens
  `zh session plan <repo> --ticket <n>`, omp with the proposal
  attached, which starts planning it at once. In every session
  `zh session plan` starts, the omp plugin (0.4.0) brings its own plan
  mode instead of omp's: a plan-session prompt, a read-only working tree,
  a reminder when a turn ends without `ask` or `propose_plan`, and the
  `propose_plan` tool, which opens omp's full-screen plan review view with
  `Save and approve`, `Save` (both store the plan in the CI and end the
  session) and `Refine` (the view's annotations return as the tool's
  result), plus Copy and `$VISUAL`/`$EDITOR` editing.
  `zh session plan` starts omp on the `plan` model role.
- The agent sessions work in clones of their own in the runner's state
  directory, `<state-dir>/agent-work/{master,plan}/<host>/<owner>/<repo>`,
  never in the user's checkouts under `~/work`: a missing one is cloned over
  ssh from the origin (`git@<host>:<owner>/<repo>.git`) in the session's
  terminal, and the plan clone borrows the master clone's objects. The
  master fast-forwards its clone to the default branch before each claim
  and waits while it has uncommitted or unpushed work.
- `zh checkout tidy [--dry-run]` keeps the checkouts of the
  CI's repositories on a host: it fetches them, fast-forwards the default
  branch of a clean work checkout, removes a cargo `target/` idle for 24 h
  and a checkout or agent clone idle for 72 h once nothing in it would be
  lost. A checkout a session holds and a `target/` cargo builds in are left
  alone; `zh checkout list` prints the repositories' origins. A maintenance
  task now sees the runner's `ZEUGHAUS_STATE_DIR`.
- `artifact_store_gb` in `ci.toml` sets the size of the CI's artifact store
  (2 GiB by default, as before). `deploy/setup-sadala.sh` mounts a Storage
  Box sub-account for the CI and the sadala runner at `<home>/storage` and
  links the CI's `ci/blobs` and `ci/sets` and the runner's `ci/blobs` and
  `ci/blob-sets` into it; while a mount is down the store refuses to open
  instead of filling the local disk.
- A runner on Windows enlists into the CI. It runs `.ps1` jobs on its own
  host under its `timeout` subcommand, which a job object backs on
  Windows. `ci.toml` marks such a runner `os = "windows"`; the CI places
  only `.ps1` jobs there and refuses a runner whose host is not the one
  configured.
- `deploy/setup-windows.sh` sets up a Windows runner host over ssh
  (`C:\zeughaus` for the building account only, the move from a boot task
  to the service, the batch logon right, the firewall rule, the toolchain)
  and installs the newest dev build there. The `windows-amd64` release
  archive is built on such a host, `wohnzimmer`, instead of the `win11` VM.
- CI: a job with `needs` may name the `channels` it runs in, so a publish
  step that depends on a build job runs for `nightly` or `release` pipelines
  only. `zeughaus-ci check` refuses a channel that is neither in
  `channels.toml` nor one of the fallback names (`tags`, `nightly`),
  and `channels` on a job with `on` is refused.
- CI tab: a cable between two jobs animates, as arrows in the colour of a
  running job, while the needed job's artifact set moves to the runner of
  the needing one, and that job's card reads `receiving <need>`.
- The omp plugin gives an agent the CI as tools: its status, pipelines and
  job logs, rerun and cancel, and `run_jobs` (below). It dials the first CI
  of `zeughaus.toml` with the state directory's client key, the way an
  editor does. `/ci` also answers the last lines of a job's output
  (`Log`) and lists the `[platforms]`.
- CI: manual job runs. `run_jobs`, one of those tools, runs named jobs
  of the repository's pipeline (for example `build-windows-amd64` and
  `check-windows-amd64`) from the agent's working tree, uncommitted and
  untracked files and the sibling checkouts its Cargo path dependencies
  point to included, in the warm workspace the pipeline uses at each job's
  place, so builds and tests are incremental. An editor's key uploads the
  snapshot as git bundles on the `/manual` path
  (`zeughaus_link::manual::RunUpload`); the CI plans only the named jobs
  from the working tree's `.zeughaus-ci/`, drops a `needs` on a job that is
  not named, gives them no secrets and puts the pipeline, event kind
  `manual`, in the channel a push to the default branch selects. The
  siblings are checked out under `<workspace>/.zci-siblings/<dir>` and
  exported as `CI_SIBLINGS`. A manual run needs a repository of `ci.toml`,
  posts no forge status, cannot be rerun and is refused for a job on a
  Windows VM. `run_jobs` answers as `ci_wait` does.
- A runner runs the periodic tasks of `<state-dir>/maintain.toml` by
  itself (a toolchain update, a dotfiles pull), one at a time while it is
  idle and holding off CI and graph jobs meanwhile, each as a terminal in
  its `Triggered` group. A failed task raises a desktop notification in
  every connected editor; `zh maintenance list` lists the last result
  of each. The wohnzimmer runner updates its Rust toolchain this way.
- `ci_wait` waits until a pipeline, or one job of it, has
  settled, and answers as `ci_pipeline` does. The pipeline is named by its
  number or by the sha of its commit right after a push, which it waits
  for if the CI has no pipeline of it yet. `/ci` gets `Find { repo, sha }`
  for it.
- `ci_timing` says where a pipeline's time went: for each
  job when it was assigned, started and ended after the pipeline was
  created, how long it staged and ran, and which inputs moved to its runner
  and whether they arrived before it was assigned. With a `job` it names the
  lines of that job's output that the longest pauses follow, from the time
  the terminal WAL keeps for every chunk, and `ci_log` can start every line
  with the seconds since the job's first output (`timestamps`). `/ci` gets
  `Timing { repo, number, job, top }` and `Log` a `timestamps` field.
- `ci_repo` says which repository of the CI the checkout
  is, by its origin: the default branch's state, the pipeline of `HEAD`,
  the channels, every job of its `.zeughaus-ci/` with the runner and place
  it runs at, its secrets and whether `run_jobs` can run it, the runners
  and the platforms. In such a checkout every other tool's `repo` may be
  omitted, and `ci_wait` without a number or sha waits for `HEAD`.
  `zh repo show [<path>]` and `zh pipeline find <sha>` give the same to a
  script. `/ci` gets `Repo { origin, sha, jobs }`.
- `omp-plugin/` is an omp plugin, `zeughaus-ci` (catalog
  `.omp-plugin/marketplace.json`): in a checkout the CI builds it puts the
  CI's view of it into the session's system prompt, watches the pipeline
  after a `git push` and reports its first failure into the session, shows
  the state in the status line and as `/zeughaus`, and ships the
  `zeughaus-ci` skill: the debug loop with `run_jobs` and how to shape a
  pipeline for the CI. Its system prompt block and skill tell the agent to
  run only the unit tier of the crates or packages it touched before a
  push; the pipelines run the rest.
- Terminal panes draw sixel and iTerm2 images (an omp chart below a table
  used to be a gap of empty rows). The controlling pane reports its cell
  size in device pixels with every resize, rows carry image spans, and an
  editor fetches each image's pixels once by content hash on the new
  `ResourceFetch`/`Resource` exchange. The mux protocol major is 4: an
  editor and a runner or CI of different builds refuse to attach until both
  have updated. Kitty graphics stay off.
- The agent tools, from 11 days of their sessions: `ci_log`
  searches a job's output by `pattern` (a regular expression) with
  `context` lines, instead of an agent fetching 5000 lines to grep them;
  `ci_pipelines` without `channel` lists every channel; `ci_rerun` and the
  new `ci_run` (a push or cron event of the default branch, as `/ci`'s
  `Queue`, so the nightly runs now without ssh to the CI host) answer with
  the new pipeline's number; `ci_status` shows the CI's build and each
  runner's (`zeughaus-runner update status` over ssh no longer needed after
  a publish); `zh pipeline wait [<number>] [--sha <sha>] [--job <job>]`
  waits up to 4 h (`--limit-minutes`) for an agent's background command,
  and exits 5 when a job is late. A read is asked again on a
  new connection after a CI restart, and the schemas carry no `maximum`,
  which omp enforced by refusing the call; the tools clamp instead. The omp
  plugin (0.3.3) teaches all of it.
- CI: a failed job's cause names the test: nextest's `FAIL [`, `TIMEOUT [`,
  `SIGSEGV [` and `SIGABRT [` lines come before its closing `error: test
  run failed`, and the excerpt is led by the first panic and its message
  when that is above the last 40 lines, so the cause is the panic.
- CI: a finished pipeline says how loaded it ran. Every job records the
  other jobs that shared its runner while it was active (`shared_with`,
  `<repo>#<n>/<job>`), and its load is its run time against its expected
  time and that count: `check-linux-arm64 3.4x expected, shared its runner
  with 2 other jobs`. `ci_status` adds the load of the job a channel's
  newest pipeline is judged by (its first failed, else its slowest),
  `ci_pipeline` shows it as `load:`, per job and with a `shared with:`
  line, and the CI tab under the pipeline's row. The omp plugin (0.3.5)
  teaches it.
- CI: responsibility claims. The CI keeps leased claims (300 s, renewed
  every minute) that an agent's terminal holds on a proposal or a
  pipeline (`ZEUGHAUS_RUNNER` and `ZEUGHAUS_TERMINAL`, which every runner
  terminal now carries). `zh claim take|renew|release` and `zh pipeline
  responsible` take, keep, drop and ask about them; the agent tools claim every pipeline
  they start or wait on, and `ci_pipeline` and a failed `ci_wait` name who
  is responsible: the holder of the earliest earlier pipeline of the
  channel that failed the same job, else the pipeline's own. A plan
  session for a proposal someone holds is refused. The omp plugin (0.8.0)
  claims a plan session's proposal, a reviewed plan's proposals and the
  pipeline its push watch follows, and tells a session whose failure
  another one holds to leave the fix to it.
- The Board shows what runs and waits: PLANNING and STARTING lanes appear
  between the columns while a proposal is planned or a master starts,
  with a flow bar on their cards; a pending approval, a requested session,
  a running or queued pipeline and a held pipeline (a ring in its
  holder's colour) pulse; a running plan says which pipelines its master
  waits on or fixes; a claimed proposal opens its holder's tab. A failed
  pipeline in a channel names who is responsible, and a click brings that
  tab to the front.
- CI: the Claude sign-in. `[claude]` in `ci.toml` makes the CI the one
  holder of the owner's Claude subscription. `zh claude
  login` (also `/zeughaus claude login` in omp and the Overview's Claude
  row) runs Claude Code's normal OAuth flow on the owner's machine: the
  browser comes back to `localhost:54545`, and the runner hands the code
  to the CI over `/ci`. The refresh token stays in the CI's OpenBao
  document and is written back at every renewal; the access token,
  renewed two hours before it expires, is patched into the `publish`
  documents as `CLAUDE_ACCESS_TOKEN`, where omp reads it instead of a
  `/login anthropic` per machine. The Overview asks for a new sign-in
  three days before the 30-day grant ends, and while the CI is signed out.
- CI advice on a project it does not build: `[advice]` in `ci.toml` names
  an Anthropic model (`claude-haiku-5-5` by default), asked with the
  `[claude]` sign-in. The editor's local runner gathers the
  project's facts on `/projects` (its work checkout at HEAD, or what its
  forge says, and the skills omp has there); the CI answers `Advise` with
  a small plan document in Markdown (a `# ` title and summary, one `## `
  section per piece of work), kept per origin until the facts change, and
  says by itself why it cannot onboard an origin (not on its Forgejo,
  already in `ci.toml`).
- CI: `Onboard` files an onboarding request already approved together with
  its tickets, ready and linked, in one step. A ticket that `runs through`
  (`auto_approve`) has its plan approved as it arrives.
- The editor updates itself. A stamped editor follows the `channel` of
  `editor.toml` (`dev` by default) at the first CI of `zeughaus.toml`: a
  newer build is fetched in the background over the CI's `/releases`,
  checked like a daemon's update and staged under
  `~/.local/share/zeughaus/app/<build>/` (`%LOCALAPPDATA%\zeughaus\app` on
  Windows; on macOS the app replaces itself). The notice "Build N is ready"
  restarts into it, and the next start switches too. A staged build is on
  trial: once it failed to stay up for 120 s three times, starts go back to
  the installed editor until a newer build is staged. `zeughaus version`
  prints `<version> build <n>`; the build jobs stamp the editor as well.
- CI: channel releases. A job with `publish = true` hands its output set
  to the CI once it succeeded, and the CI keeps it as the release of the
  pipeline's channel (the two newest per channel; the build is the
  pipeline number) before the job ends with `published <channel> build
  <n>`. Jobs see `CI_CHANNEL`. Hosts and editors fetch releases over
  `/releases`; `serve --https <addr>` serves them over HTTPS under the
  CI's own key, which `deploy/bootstrap.sh` pins (`--pin`).
- `zeughausd install` retires a `zeughaus-runner` an older install left:
  it stops and removes the runner's service, binaries and (system
  profile) the desktop profile's editor and menu entry, moves the runner's
  state directory into the worker's (merging by rename, naming what both
  held), and drops what only the runner kept, `name` and `addresses` of
  `enlist.toml` among it.

### Changed

- The runner is a user's worker: `zeughaus-runner` is `zeughausd`, and its
  command-line half is `zh`. `zh node trigger` and `zh worker hold` take
  `--host` and `--user` instead of an endpoint URL.

- The command line `zh` (crate `zeughaus-cli`) reads noun then
  verb: `zh host list`, `zh term list|read|send|open`, `zh node trigger`,
  `zh worker hold`, `zh maintenance list`, `zh checkout tidy|list`, `zh ci
  status`, `zh repo show`, `zh pipeline
  list|show|find|wait|timing|rerun|cancel|run|responsible`, `zh job
  log|run`, `zh state list|get|delete`, `zh ticket
  list|read|propose|onboard|done|reevaluate|write-plan`, `zh session
  show|open|plan|master|work`, `zh claim take|renew|release`, `zh ask
  post|close`, `zh claude login|status|token`, `zh release` and `zh
  version`. Every command has help (`zh --help`, `zh <noun> --help`) and
  `--json`, which prints one JSON value; results go to stdout, messages
  and `error: <message>` to stderr, and one table of exit codes holds for
  every command: 0 done, 1 failed, 2 usage, 3 not found, 4 no answer (no
  CI or host configured, unreachable, refused, timed out), 5 a waited-on
  job is late. `--ci <url>` and `--state-dir` are global options, and
  `--repo` defaults to the repository of the checkout at the working
  directory. omp's `models.yml` runs `zh claude token`.

- `zeughausd` and `zeughaus-ci` parse their command lines with clap, with
  help on every command; `zeughausd worker` and `shim` are hidden.
  `zeughaus-ci plan` takes the folder as `--dir DIR` and an upstream as
  `--of REPO` (`zeughaus-ci plan --dir .zeughaus-ci push main`), and
  `zeughaus-ci run <repo> push|tag <ref>` takes the commit as `--sha SHA`.

- CI: a runner is one user of a host. `ci.toml` pins hosts under
  `[hosts.<alias>] fingerprint`, and `[runners.<name>]` names its `host`
  and `user` instead of a `fingerprint`. `enlist.toml` has no `name` and
  no `addresses`: the CI names the runner, and the host announces its
  addresses. Workers enlist through their host's daemon. The enlist
  protocol is major 15: runner and CI update together.

- CI: `ci_log`, `ci_timing` and failure excerpts read the archived log, a
  line being a run of wrapped rows; they read its last 200,000 rows.

- A workspace belongs to the daemon, per user, in
  `users/<user>/workspace.json` (version 3); a workspace file of an
  earlier version is not read.

- weida is the crates.io release `=0.1.0-alpha.21`.

- The updater replaces `zh` beside the daemon together with it; the editor
  beside it is left alone and updates itself.

- The updaters follow the CI's channel releases instead of
  `https://zeughaus.doodleshnookie.net/updates`: a daemon those of the first
  `[[ci]]` of its `zeughausd.toml`, over `/releases` with its host key (a
  daemon without one follows nothing), the CI those on its own release
  shelf. `update.toml` holds only `channel` (a `url` is refused), and
  `update status` says `following <channel>`.

- CI: the nightly round skips a repository whose default branch is at the
  commit its newest nightly already passed (`[ci] <repo> nightly: <sha>
  already passed in #<n>; round skipped`): no pipeline, no status, no daily
  cleanup. After a failed nightly at that commit the round runs again; a
  nightly queued by hand and a rerun always run.

- CI: the build number is no longer compiled in from `ZEUGHAUS_BUILD`. A
  binary carries a slot of zeros that the build job fills with the pipeline
  number after linking (`zh release stamp <build> <file>...`,
  signed again on macOS), so a warm build recompiles only what the commit
  changed instead of zeughaus-runner and zeughaus-ci every time. The
  darwin build compiles the editor and the runner in one cargo invocation,
  with one feature resolution.

- CI: check builds carry line tables only
  (`CARGO_PROFILE_DEV_DEBUG=line-tables-only`), which keeps file:line in
  panics and backtraces and shrinks the warm target directories; local
  builds keep full debug info. nextest's `ci` profile (nightly and tag)
  runs without fail-fast, so one crashing test no longer cancels the rest.

- Board: Enter or a press on a ticket's card opens its popout in every
  state, planning and running included; only a plan session without a
  ticket still brings its tab to the front. The session line of a card
  brings its session's tab to the front, its `after #n` and included
  tickets open those tickets, and a pipeline its master holds opens the
  channel at that pipeline. The popout's `waits for` names link too.

- CI: the channel key `clean` is now `daily_cleanup`, and wipes only for
  the nightly round. The pipeline the CI's nightly round starts in a channel
  with `daily_cleanup = true` starts each place's workspace from nothing,
  once a day, so `target/` does not grow across days of development; a
  nightly queued by hand (`ci_run`), a rerun and a tag build warm. The
  channel's `on` must name `nightly`. `/ci` refuses the round's actor
  `nightly` for a nightly queued by hand. `clean = true` still parses,
  does nothing, and `zeughaus-ci check` warns about it. zeughaus's
  `nightly` channel has `daily_cleanup`; `release` no longer wipes.

- The omp plugin has no channel of its own: `check-omp-plugin` runs in the
  `dev`, `nightly` and `release` pipelines like the builds, and
  `publish-omp-plugin` publishes from a push to `main` once
  `omp-plugin/package.json` names a version the registry does not have.
  The `omp-plugin-v<version>` tags are gone.

- The omp plugin (0.17.0) shadows omp's `ask` only in masters and plan
  sessions (`ZEUGHAUS_PLAN`, `ZEUGHAUS_PLAN_SESSION`), and hands omp's plan
  review to zeughaus only in plan sessions. Every other omp in a zeughaus
  terminal, a work shell's included, keeps omp's own ask and plan review;
  `/zeughaus save` still stores its plan as a ticket by hand.

- A project group without a work shell no longer spends a tab on the
  `~/work/<name>` button: a terminal glyph in the group's header, left of
  the channels, opens the shell, or brings it to the front once it is open
  (it stays a tab of the group). The Projects header's project search is a
  search glyph beside its label in both bar placements.

- The Board has no QUEUE column any more: RUNNING lists the running
  tickets, then a `queued N` separator (`queued N, paused` while the queue
  is paused) and the approved tickets below it in the order masters take
  them. The column's count is its running tickets.

- The omp plugin (0.15.0) asks the CI itself, over its weida API with
  `@tuco86/weida`, instead of running the command line for every
  question; it runs `zh` only for `run_jobs`, `ci_state_get` and `claude
  login|status`. The texts `zh` prints around the CI's answers (the
  `<zeughaus-ci>` block, a late job's report, a session's description, the
  claim lines, the plan header, the tools' answers) are ported and held to
  the Rust originals by shared cases in
  `omp-plugin/fixtures/`. The plugin is the npm package
  `@tuco86/zeughaus-omp` in the Forgejo registry, published by a tag
  `omp-plugin-v<version>` (channel `omp-plugin`); the marketplace catalog
  `.omp-plugin/` is gone.

- The omp plugin (0.16.0) depends on `weida` from npmjs.org instead of
  `@tuco86/weida` from the Forgejo registry, which stops at
  0.1.0-alpha.13 and is to be deleted there; the API is the same. With
  weida's win32-x64 prebuild the plugin runs on Windows too, and
  `omp-plugin/bunfig.toml`, which mapped `@tuco86` to the forge for the
  plugin's own install, is gone.

- omp gets the Claude token from the CI instead of OpenBao:
  `zh claude token` asks the CI (`CiRequest::ClaudeToken`)
  and prints the current access token, and `models.yml` uses it as the
  `apiKey` command. A renewal revokes the previous token; omp runs the
  command again after the 401 and gets the new one, where a copy in
  OpenBao could be stale. The CI keeps the access token and its expiry in
  its own document and goes on with it after a restart, so an update no
  longer renews (and revokes) the token, and it logs every renewal.
  `[claude] publish` is gone; a `ci.toml` that still has it is refused.

- Secrets in OpenBao are organised by user, then by reader: the CI's own
  document is `zeughaus/zeughaus`, a job's granted secrets come from
  `zeughaus/<origin>/shell`, then `zeughaus/shell`. The CI no longer reads job secrets
  itself: it mints a wrapped, single-use job token per run (token role
  `zeughaus-job`, policy `zeughaus-job-<repo>`, from the new
  `zeughaus-ci job-policies`), and the runner redeems it, reads the
  granted names, revokes it, and masks their values as `*` in the log the
  CI keeps. A wrapping token redeemed by someone else stops the job with an
  alarm. `Assign` carries a `SecretHandoff` instead of values; CI and
  runners of different builds cannot run jobs with secrets together.
  `deploy/ci/openbao.sh` writes the AppRole and policy `zeughaus` (it
  replaces `zeughaus-ci`, which reached `hannes/omp`), the token role and
  the job policies. `secrets-check` reports granted names per repository
  as `<repo>: NAME ok|missing`. Onboarding no longer checks granted
  secrets; the owner runs `openbao.sh` after it for the job policy.
- A runner's work shells, agent sessions and pane shells start with no
  secret value in their environment. The shim mints an OpenBao token per
  terminal (token role `zeughaus-terminal`, 7 days at most, revoked when
  the terminal's program ends) that reads only the documents of its kind:
  `zeughaus/<origin>/shell` and `zeughaus/shell` for a work shell,
  `zeughaus/shell` for a pane's, `zeughaus/<origin>/omp` and `zeughaus/omp`
  for an agent session, so release keys and forge tokens stay out of agent
  sessions. The terminal gets it as a 0600 file (`ZEUGHAUS_BAO_TOKEN_FILE`)
  and its documents in `ZEUGHAUS_SECRET_DOCUMENTS`; the log masks their
  values. `zh secret list|get|exec|set|delete` reads them with that token
  and writes as the user.
- The omp plugin (0.11.0) resolves `${secret:hannes/omp/<doc...>/<FIELD>}`
  in bash commands when they run and adds the `secrets` tool, which lists
  documents and field names.
- The omp plugin (0.20.0) resolves `${secret:NAME}` from the terminal's
  documents through `zh secret get`, refuses bash commands that would print
  a secret value into the transcript (`zh secret get` outside a `$(...)`,
  `get-secret <path>`, `bao kv get`, the token file), and carries the
  `zeughaus-secrets` skill.
- Scrollbars in the editor are a 4 px thumb without a track (`iced_tabs::scroll`):
  hidden until the cursor rests on the bar for 400 ms or the view scrolls,
  then held for 1 s and faded out over 300 ms. The tab bar, the palette,
  the CI pages, the Board, the ticket popout and the notice center use them.

- The Board of a project no CI builds shows the CI's plan for it: its
  summary, then its sections as cards to choose, and a preview of what
  `Onboard with N tickets` files (one ticket per chosen section, each after
  the one before), in place of a bare `Onboard` button.
- A job's transcript opens in a tab of its own (`#<n> <job>`) right after
  its channel's tab in the project's group, instead of beside the
  pipeline list; pressing the job again brings the tab to the front, and
  closing it closes the transcript.
- CI: a planned proposal follows its plan: back to `open` when the plan is
  rejected, `done` when the plan is done.
- CI: nightlies are one CI-wide round instead of per-repository cron
  schedules, after every repository's 04:00 cron jobs started at once on
  one runner and failed. `ci.toml` sets the time, `[nightly] at = "HH:MM"`
  (the CI host's local time); then the CI queues a `nightly` event of every
  repository's default branch and runs nightly pipelines one at a time
  across the whole CI, in repository name order. A job selects it with
  `on = ["nightly"]`, a grant or channel with `nightly`, and it sees
  `CI_EVENT=nightly`. The `cron` event kind, cron expressions and `CI_CRON`
  are gone: a `cron` pattern now fails a pipeline's setup with `unknown
  pattern kind`. `ci_run` takes `event: "nightly"`, `zeughaus-ci run <repo>
  nightly` and `plan nightly` replace their cron forms, and stored
  records and queued events of cron kind read as nightlies.
- CI: artifact sets move by content instead of as one tar. A set is a
  manifest of its files by BLAKE3 root (new crate `zeughaus-blobs`); the CI
  keeps a store of zstd-compressed files (3 days, 2 GiB) and every runner a
  cache of the files it fetched (7 days, `blob_cache_gb` in `enlist.toml`,
  8 GiB by default). The producing runner uploads only the files the CI
  lacks, compressed, and a consuming runner downloads only the files its
  cache lacks, so a file that did not change crosses an uplink at most
  once. `ci_timing` shows per input how many compressed bytes moved next
  to the set's size. The enlist protocol is major 7: CI and runners refuse
  each other until both run this build.
- The enlist protocol is major 8: a runner's hello names the CI build it
  runs, for `ci_status`. CI and runners refuse each other until both run
  this build.
- weida is a git dependency pinned to a commit of its public GitHub mirror
  instead of a path dependency on the sibling checkout `../weida`, so work in
  progress there no longer changes what zeughaus builds locally or in the
  CI. The jobs drop `weida.sh`, the `..\weida` junction and the
  `FORGEJO_READ_TOKEN` they needed to fetch weida's `main`.
- Every host updates itself from the release channels, the CI's own hosts
  (sadala, the `tuco-pc` service runner) and the Windows runner included;
  `zeughaus-ci` follows a channel too. The updater is the new
  `zeughaus-update` crate, which both binaries use. A build is run once as
  `<binary> version` (it must print `<version> build <n>`) before anything
  is replaced, the replaced binary stays as `<binary>.previous`, and a new
  build is on trial: confirmed after 120 s of running, put back
  automatically on its 4th unconfirmed start and refused until a newer one
  is published. `zeughaus-runner update status|rollback`, `zeughaus-ci
  update status|rollback` and `version` report and undo it. A Windows
  runner updates only while idle and restarts through its `runner.cmd`
  loop. Release archives carry `share/` (units, desktop entry, icon, VM
  scripts, plist, `maintain.toml`) at their repository paths, and
  `zeughaus-runner install <desktop|macos|service|windows>` and
  `zeughaus-ci install ci` write a host's binaries and files from an
  unpacked archive and set it to follow `dev`; the first start of each
  newly installed build rewrites those files. `deploy/bootstrap.sh`,
  `setup-service-runner.sh`, `setup-sadala.sh`, `setup-windows.sh` and
  `windows/bootstrap.ps1` replace `install.sh`, `install-sadala.sh`,
  `install-runner-user.sh`, `install-macos.sh`, `install-windows.sh`,
  `build-aarch64.sh` and `windows/install.ps1`, so no script builds from a
  checkout or copies binaries. The service runner's and the CI's binaries
  move from `/usr/local/lib/zeughaus` to `/var/lib/zeughaus/bin` and
  `/var/lib/zeughaus-ci/bin`, and the VM scripts to
  `/var/lib/zeughaus/lib/vm/win11`.
- zeughaus's own pipeline times every step (`== <command>: <s> s`), pins
  the Rust toolchain in `rust-toolchain.toml` and the image's tag, and
  keeps weida in one cache checkout that a manual run fetches its sibling
  into, so cargo does not rebuild weida between pipelines and manual runs.
- A runner's locked `Triggered` group, and a CI section's group of a
  repository without channels, is shown only while it holds a tab: it no
  longer sits empty in the tab bar between runs.
- A run ends when its program ends. The terminal of a `Job` node's run, of
  a CI job and of a maintenance task closes with its program whatever the
  exit code, and the exit code is the program's; the WAL under
  `<state-dir>/runs/<id>/`, and the CI's transcript, is what a failure
  leaves. No shell follows a failed run any more, on a host, in a
  container, in the Windows VM or on a Windows runner, so the VM no longer
  stays up for a day after a failure and a CI job's excerpt is the last 40
  lines of its output. A restarted runner closes the terminals of the runs
  it finds recorded as ended.
- CI: the artifacts of a job reach the runner of a job on another runner
  while they are packed. The producing runner no longer writes a tar file
  and measures it first: it sends the tar as 1 MiB chunks, the CI relays
  them as they come and the consuming runner unpacks them as they arrive,
  so neither runner needs the disk for a second copy and a set of
  gigabytes starts moving at once. A job with several inputs fetches them
  in parallel, and each transfer is reported to the CI, which keeps when it
  began and ended and how many bytes moved, or why it failed, in the job's
  record. This changes the enlist protocol: a runner built
  before is refused until it is updated.
- CI: the artifacts of a job that ended are fetched early. A job that needs
  them and is placed on another runner no longer waits until it starts to
  have them downloaded: while it still waits for its other needs, the CI
  tells its runner to fetch them at once. The job moves them in when it
  starts, or fetches them itself if that failed, so a final step that needs
  the builds of several platforms finds most of its inputs on its runner
  when the slowest build ends. A job that is skipped or cancelled before it
  starts has what was fetched for it deleted.
- CI: a job's workspace is chosen by its place, not by its name:
  `ci/work/<repo>/host`, `image-<image>` or `machine-<vm>`. Every job of a
  repository at one place on one runner, of any pipeline and manual runs
  too, shares it and runs one after another, oldest first, so a build finds
  the warm tree the one before left. A job waits with `waiting for <job> in
  workspace <ws>` (a job of its own pipeline), `workspace <ws> in use by
  #<n>` or `workspace <ws> queued for #<n>`. A checkout is `Clean`
  (`git clean -ffd`, so `target/` and other ignored files stay) or `Wipe`
  (`-ffdx`): a channel marked `clean = true` in `channels.toml` starts the
  first use of every place in its pipelines from nothing. This
  changes the enlist protocol to major 5: a runner built before is refused
  (`protocol 2 is not 5`) until it is updated, and the CI and its runners
  are installed together. Workspaces of the old names are not reused: copy
  or rename one to its place name to keep its tree, the rest go with the
  runner's disk budget.
- CI: zeughaus's own pipeline is a build job and a check job per platform
  (`build-<p>`, `check-<p>` for `linux-amd64`, `linux-arm64`, `darwin-arm64`
  and `windows-amd64`; the check `needs` its build and finds its `target/`
  warm). Every platform now runs clippy with `-D warnings`, the doctests and
  the unit tier of the tests on a push or manual run, both tiers on the
  nightly cron and a tag, and `linux-amd64` also `cargo fmt --check`;
  `publish` needs all eight jobs. The old `gate`, `linux-amd64`,
  `linux-arm64`, `darwin-arm64` and `windows-amd64` jobs and the
  `windows-runner` channel are gone, and a push to a branch other than
  `main` starts nothing. A build job exports `ZEUGHAUS_BUILD` itself, so the
  pipeline number no longer invalidates the shared workspace's builds.

### Removed

- "Terminal / Reopen" and the archive of closed terminals on the host: a
  terminal's log lives in its shim until the shim ends. A run keeps its
  `exit` record and artifacts, and no `wal`.
- The `service` install profile, `deploy/setup-service-runner.sh` and
  `--feed-addr`: the `system` profile serves every user of a host.
- The runner's own listener, `endpoint` file, `runner.pem` and `clients/`,
  and the names `<name>.runner.zeughaus`: editors reach hosts through
  their daemon.
- The CI's `/mux` service, `zeughaus-mux` (its workspace half is
  `zeughaus-workspace`), `zeughaus-terminal`, `iced_terminal` and the
  wezterm crates under `third_party/`.
- The `Job` node's `keep_on_failure` setting. A saved graph that still has
  it loads, and the row is ignored.
- CI: the job header key `cache` has no effect any more. It still parses,
  and `zeughaus-ci check` warns that a repository's jobs at one place share
  one workspace and a checkout keeps ignored files.
- CI: busy detection. A runner no longer measures its GPU, the editor's
  busy toggle and the `/busy` path are gone, the CI never holds a job back
  for a busy runner and freezes no running job. The job header key
  `when_busy` still parses and `zeughaus-ci check` warns about it; a
  `[busy]` table in `enlist.toml` is refused, so remove it before the
  update. The enlist protocol is major 6: runner and CI update together.
- The MCP server `zeughaus-cli mcp` and its `ticket://` resource. The omp
  plugin `@tuco86/zeughaus-omp` (0.19.0) registers the same 19 tools
  itself over weida, `run_jobs` and `ci_state_get` through `zh job run`
  and `zh state get`, and `doc_read` reads a ticket. Remove the `zeughaus`
  server from omp's `mcp.json`.
- `ci overdue`: `zh pipeline wait` exits 5 when a job is late.

### Fixed

- Windows: what a host job or maintenance task leaves running gets 5 s to
  end by itself before its job object ends it. `rustup update` replaces
  itself there from a helper that copies the new `rustup.exe` once rustup
  has exited; `timeout` ended the helper with rustup, mid-copy, which left
  `rustup.exe` empty and every cargo and rustc proxy failing with "not a
  valid application" (wohnzimmer, rustup 1.29.4; griasdi dev #857).

- Windows: a terminal whose child exited closes its pseudo console. ConPTY
  keeps its output open until then, so the reader never ended and every
  terminal the runner ever ran left a `conhost.exe` behind (wohnzimmer had
  1075 after nine days). They used up the desktop heap of the runner's
  non-interactive desktop, and from then on every GPU test of a CI job
  there crashed with an access violation in `ntdll.dll` (nightly #226).

- CI: a nightly or tag of a commit GitHub does not have yet still becomes
  a GitHub release. Nothing mirrors Forgejo to GitHub; only checkouts that
  push to both forges carry commits there, so a commit pushed from an
  agent's clone was missing and GitHub refused the release with 422
  (nightly #228). `publish` now pushes the commit as the release's tag
  first when GitHub does not know it.

- The omp plugin (0.16.1) finds a session's `local://` plan where omp
  keeps it: on Windows, when the artifacts path is long, and without an
  artifacts directory, omp writes `local://` files under
  `<tmpdir>/omp-local/<session id>/`, so `submit_plan` on wohnzimmer
  answered `No plan at local://...`. `submit_plan`, omp's plan-review
  hand-off and `/zeughaus save` now look in both roots, the artifacts one
  first.

- CI: a runner's workspace budget no longer deletes a workspace a job is
  using. The sweep after a job's end only spared jobs whose process had
  already started, so the next job of the same place, assigned the moment
  the CI learned of that end, lost its checkout mid-run (atik: `Cargo.toml`
  gone between clippy and nextest, cargo's dep-info files vanishing). A run
  now holds its workspace from staging until after its own sweep, and the
  sweep removes only workspaces no run holds; a job that arrives while its
  workspace is being removed waits for the removal and checks out afresh.
- CI: a pipeline of an annotated tag runs, reports and releases the commit
  the tag points at. It carried the tag object's sha from the forge's
  push, which GitHub refused as a release target, so the `v0.2.0` and
  `v0.2.1` releases reached the update channel but not GitHub.
- CI: a job in an Apple container sees a clock that agrees with the files it
  writes. The VM's clock could run behind the host's while files written
  through the mounts carry the host's time, so build tools saw sources and
  outputs from the future. The container now sets its clock from the host's
  (5 ms ahead) before the job starts, and a job whose image cannot do that
  gets a warning in its log.
- CI: a job that ends before its program starts (skipped because a need
  failed, cancelled, failed while staging, or skipped for an offline
  runner) no longer shows an input as still arriving. Its runner's report
  of that transfer's end came after the job had ended and was ignored, so
  the CI tab animated the cable and `ci_timing` said `receiving` for good.
  Such transfers now end with the job, and the CI closes them in stored
  records when it starts.
- CI: a runner's image cleanup no longer removes the blobs of an image
  another job is building. A container job builds its image under
  `zeughaus-runner image-lock <state-dir>/ci/images.lock -- ..`, which holds
  the lock shared, and the cleanup after a container run takes it
  exclusively: while a build holds it, the cleanup is skipped
  (`images not pruned while an image builds` in the runner log) and the end
  of the next container run prunes; a build that finds the cleanup running
  waits for it (`image build waits for the runner's image cleanup` in the
  job's log). Apple's `container image delete` and `prune` collect blobs no
  tag references yet, which made a parallel `container build` fail with
  exit 71.
- Windows: an update no longer fails with `cannot remove
  <binary>.previous.old: access denied` while a terminal of the build before
  the previous one is still open. A running executable cannot be removed
  there, so that build is moved aside under a name of its own and removed
  by a later update once nothing runs from it.
- omp's inline images are no longer cut off at the top once they scroll
  into the history. A terminal now names itself `TERM_PROGRAM=kraxn` and
  sets `PI_FORCE_IMAGE_PROTOCOL=kitty` and `PI_FORCE_HYPERLINKS=1`: omp
  does not know kraxn and drew SIXEL, which it re-sends cropped when an
  image's upper rows move into the scrollback, and sent no links. Kitty
  graphics place every image row on its own, so a row in the history keeps
  its part of the picture. Terminals opened before the update keep their
  environment.
- A maintenance task's terminal no longer stays open for good after the
  task ended: every run of a task closes the terminal of the task's run
  before, so each task keeps the log of its last run only. Before, every
  run left a finished terminal with its log in memory, about ten more per
  hour on a host with a few tasks.
- The daemon raises its soft limit of open files to the hard limit at start
  (`[daemon] open files: soft limit <n> (was <m>)`), and gives the shims and
  workers it starts the original one back. Every terminal holds about seven
  descriptors of the daemon, so under launchd's 256 a macOS daemon stopped
  starting shims (`Too many open files`) at a few dozen terminals.
- A daemon started from a terminal of a daemon that restarted itself starts
  its worker at once again. The restart marked the new process through
  `ZEUGHAUSD_REEXEC`, which every worker, shim and terminal of it
  inherited, so such a daemon (a test daemon of a macOS CI job, nightly
  #287) took itself for a restart and waited 30 s for a worker it never
  started. The marker now names the restarted process's id and leaves the
  daemon's environment at its start.

## [0.2.1] - 2026-10-16

### Fixed

- A CI job's transcript fills its pane and wraps at the pane's edge: it
  stayed at 80 by 24 cells, so its last line sat in the middle of a tall
  pane and lines ran past the right edge of a narrow one. The pane now
  sizes the transcript (the CI rewraps it to the pane that asked last).

### Removed

- The `darwin-amd64` release archive: Apple's macOS releases after 26
  run on Apple silicon only. An Intel Mac runner logs that no release is
  built for its platform and stops looking for updates; one built from
  this version refuses a manifest that still lists `darwin-amd64`.

## [0.2.0] - 2026-10-15

### Added

- Terminals speak kitty's keyboard protocol to a child that asks for it
  (Shift+Enter, Ctrl+letters and key releases are unambiguous), negotiated
  in-band so it works through ssh. Delete stays `CSI 3 ~` under it, not
  the Backspace byte WezTerm's encoder sends.
- OSC 9 and OSC 777 notifications from a terminal appear on the desktop,
  unless its pane is focused in the focused window.
- Ctrl+click on an OSC 8 link opens it with the platform's handler
  (`http`, `https` and `file` links only), also while the child reads the
  mouse.
- The wheel scrolls programs on the alternate screen that do not read the
  mouse (`less`, `man`), by turning into cursor keys as in xterm.
- `zeughaus ctl ... click X Y [BUTTON] [MODS]` holds modifiers across a
  click.
- `Ctrl+PageDown` and `Ctrl+PageUp` switch to the next and the previous tab
  across every runner's section, wrapping at the ends, also while a
  terminal has the keyboard; its child (vim, tmux) no longer receives them.
  Not while the palette or a rename field is open.
- CI: an editor can rerun a pipeline (its event again, pinned to the same
  commit) and cancel a running one (jobs killed or skipped, the pipeline
  ends as `cancelled`, no red alert); a failed job's cause line and log
  excerpt are part of the pipeline view.
- CI: the service `zeughaus-ci` runs pipelines that
  a repository defines as scripts in `.zeughaus-ci/` (TOML headers: `on`, `needs`,
  `image`, `machine`, `platform`, `cache`, `secrets`, `when_busy`, `env`,
  `timeout_minutes`) on the runners that enlist into it:
  - jobs run on the host, in rootless podman containers (Apple `container`
    on macOS), or in a managed Windows VM;
  - pushes to a ref coalesce;
  - artifacts pass between jobs;
  - commit statuses go to GitHub or Forgejo;
  - expensive jobs wait or freeze while the GPU is busy;
  - a failed job's terminal becomes a shell where it ran.

  Subcommands: `zeughaus-ci serve|check|plan|run|status|log|forge-check|secrets-check`.
  `deploy/install-sadala.sh` installs it with a runner on sadala, from
  atik, where `deploy/build-aarch64.sh` builds both for aarch64 Linux in a
  native arm64 container. Editors list CIs as `ci = [..]` in `zeughaus.toml`.
- `zeughaus-runner timeout <seconds> -- <program> [args..]` runs a program
  under a deadline (`SIGTERM` to its process group, `SIGKILL` 60 s later,
  exit 124), because macOS has no `timeout`; host CI jobs use it.
- `vm/win11/vm.sh toolchain` installs the build toolchain into the golden
  image, and a persistent cache disk is attached as `W:`.
- The workspace gate runs on the CI for every push (`.zeughaus-ci/gate.sh`) and
  reports `zeughaus/gate` on the commit in Forgejo.
- The section of a runner that measures its GPU shows whether it counts as
  busy (a play or pause circle, filled when overridden) and cycles the busy
  mode on click: `auto` follows the GPU measurement, `busy` and `free`
  override it until set back. The mode survives a restart
  (`<state-dir>/ci/busy-mode`). New `/busy` endpoint and `machine` event;
  editor and runner must be updated together for the control to appear.
- `deploy/macos-app.sh` builds `Zeughaus.app` around a release build of the
  editor: the Info.plist that names the app, and an icns `render.py` draws
  at the ten sizes the Dock, the switcher and Finder ask for.
- A CI failure says why and a red default branch makes noise. A failed
  job keeps the 40 log lines before its exit (`<run>/excerpt`); its
  commit status names the cause line (`panicked at ...`) instead of the
  exit code, prefixed `red since #<n>:` while the default branch stays
  red. `zeughaus-ci status` leads with each default branch's streak and
  prints the excerpt of every failed job of the newest pipeline;
  `zeughaus-ci log <repo> <n> <job> [--tail N]` prints a job's log as
  plain text. A job turning the default branch red, and every red
  pipeline after its first hour, notify every connected editor's desktop
  (new `ci` event: editor and runner must be updated together). A push to
  the default branch without `.zeughaus-ci/` is recorded as `no-jobs` and
  posts an error on `zeughaus/pipeline`.
- CI placement by platform: `[platforms]` in `ci.toml` maps a platform name
  (`linux-amd64`, `darwin-arm64`, ...) to a runner or a Windows VM of one,
  and a job's `platform` header key (exclusive with `machine`) runs it there;
  with an `image` it runs in a container on that runner instead of the
  default runner. `when_busy = "freeze"` on a placement that resolves to a
  host is refused when the pipeline is set up. Jobs see `CI_PLATFORM`.
- A runner on macOS runs container jobs in Apple's `container` (Homebrew
  formula `container`) instead of podman, started on demand by the first job.
  Its inputs are mounted writable and a job in it is not frozen while the
  GPU is busy (the runner logs that it cannot).
- `zeughaus-runner release keygen|bundle|verify` makes and checks signed
  release bundles: per platform one `zeughaus-<version>-<platform>.tar.gz`
  (`.zip` on Windows), a `manifest.json` and its Ed25519 signature
  `manifest.sig`. The public key is compiled into the binary; the seed
  comes from `ZEUGHAUS_UPDATE_KEY`.
- A runner updates itself: with `<state-dir>/update.toml` (`channel`, and
  `url`, default `https://zeughaus.doodleshnookie.net/updates`) it checks
  the channel once a minute, and installs a build newer than its own after
  verifying signature, size and SHA-256. It replaces itself and the editor
  beside it (`zeughaus` next to it on Linux, `~/Applications/Zeughaus.app`
  on macOS; never `zeughaus-ci`), sends running editors `SIGUSR1` and
  restarts itself the way its own `SIGUSR1` does. Without the file nothing
  changes. Runners that carry the CI (sadala and the service runner on
  tuco-pc) have none, so a broken build cannot take down what would publish
  its fix. Unix only.
- zeughaus's own pipeline builds every platform and publishes it:
  `.zeughaus-ci/` has one build job per platform (`linux-amd64` on tuco-pc,
  `linux-arm64` in an Apple `container` on atik, `windows-amd64` in the
  Windows VM, `darwin-arm64` and `darwin-amd64` on atik's host) and
  `publish.sh` on sadala, which signs the five archives into a release. It
  goes to `https://zeughaus.doodleshnookie.net/updates/<channel>/` and, for
  the nightly cron and `v*` tags, to a GitHub release (`nightly-<date>` as a
  prerelease, seven kept). Channels `dev` (push to `main`), `nightly` and
  `release` (tag) are in `.zeughaus-ci/channels.toml`; two secrets,
  `ZEUGHAUS_UPDATE_KEY` and `ZEUGHAUS_GITHUB_TOKEN`, live in OpenBao
  `secret/zeughaus/ci`. This replaces the macOS job that zipped
  `Zeughaus.app` for Apple silicon. `deploy/macos-app.sh` honours
  `CARGO_TARGET_DIR` and takes an optional target triple. The runner builds
  on Windows; it neither enlists there (an `enlist.toml` is reported and
  ignored) nor offers `timeout`.
- A CI gets a `CI <label>` section in the tab bar, one for each URL under `ci`
  in `zeughaus.toml`: a `Runners` tab
  with a table of the enlisted runners, the Windows VM, their
  coloured state and their running jobs (each opens its transcript), and
  a locked group per repository with one tab per channel, its dot coloured
  by the channel's newest pipeline. A channel tab lists its pipelines in a
  plain scrollable, newest on top: what started each (`#200 push to main
  abcdef0 by cebor`), its status, when it started (`3h ago`, the exact time
  on hover; running pipelines and jobs count up live) and commit subject,
  and its jobs as a DAG of cards with cables drawn by the node graph's
  renderer; pressing a job shows its transcript read-only in the terminal
  widget, live while it runs. The busy control stays on the section of the
  runner that measures it. New `/ci` endpoint and `ci` pipeline event: editor
  and CI must be updated together. The CI fills in the commit
  subject of records from before it was kept once at start.
- Channels: `.zeughaus-ci/channels.toml` lists `[[channel]]` tables of
  `name` and `on` patterns; the first match names an event's channel, else
  the branch, `tags` or `cron`. `zeughaus-ci check|plan|status` show
  it. Job transcripts are kept on the CI with their pipeline record.
- Every terminal writes a WAL of its output with a timestamp per chunk:
  job runs to `<run>/wal`, shells to `wal` in their shim directory
  (rotated at 64 MiB, removed with the terminal).

### Changed

- CI secrets come from OpenBao instead of files under
  `<state-dir>/secrets/`: `[secrets]` in `ci.toml` names the KV v2
  document, the CI logs in with the AppRole `zeughaus-ci` whose
  secret_id `deploy/ci/openbao.sh` seals with `systemd-creds`, and reads
  at use time, so a rotated token takes effect without a restart. A repo
  that names secrets needs `[secrets]`. While OpenBao is unreachable the
  hook answers 503 and the forge redelivers. New `zeughaus-ci secrets-check`
  lists every named secret as `ok` or `missing`.
- A job run's output is `<run>/wal` instead of the raw `<run>/log`;
  `/runs` serves `wal` instead of `log`. Runs from before keep their `log`,
  and `zeughaus-ci log` and the failure excerpts read both.
- The CI keeps the newest 200 pipelines per channel instead of per
  repository, and removes a pruned pipeline's transcripts with it.
- Runners enlist into the CI. A runner with `<state-dir>/enlist.toml` (`ci`,
  `name`, `cpus`, `budget_gb`, and the tables `[containers]`, `[busy]` and
  `[machines.<name>]`, which moved there from `ci.toml`) dials it on the new
  `/enlist` path, executes the jobs it is assigned as its own runs and streams
  their logs to the CI, which stores them; artifacts between jobs on
  different runners go through the CI on `/artifacts`. `ci.toml` lists the
  runners that may enlist: `default_runner` and `[runners.<name>]`
  (`fingerprint`, `machines`, `wait_minutes`), and drops `budget_gb`, `[busy]`,
  `[containers]` and `[machines.*]`. `unix-host` machines are replaced by
  enlisted runners: `machine = "atik"` runs on the runner `atik`, a launchd
  agent installed by `deploy/install-macos.sh`, and a job whose runner
  is offline for `wait_minutes` is skipped, not failed. Editor, runner and CI
  must be updated together.
- The mux protocol is major version 3: a key carries press or release, and
  a notification is a terminal event. Editor and runner must be updated
  together.
- A shell keeps 20 000 rows of history in the runner; an editor caches 1 000
  rows per terminal around its viewport and fetches the rest on scroll.
- A section header's `+ Shell`, `+ Graph` and `+ Group` are glyphs from the
  bundled Nerd Font with tooltips. `iced_tabs` header controls are
  `Control`s with an optional font and tooltip.
- Each runner holds its own graphs: it loads them from
  `<state-dir>/graphs/<id>.zgh` (one file per top-level graph), serves them
  to editors on the new `/graph` link path, applies their edits and writes
  the files back at most once per second and on restart and stop. Editor
  and runner must be updated together.
- The editor connects to the runner of its state directory through
  `<state-dir>/endpoint`, which a runner writes at start, and to every URL
  in `remotes = [..]` of `<state-dir>/zeughaus.toml`; both files are
  re-read when they change.
- Save exports the focused graph; Load imports a file as a new graph with
  fresh ids into the runner of the section in front.
- The CI is a separate binary, `zeughaus-ci`, and no longer a thread of the
  runner. It listens on `10.8.0.1:7444` on sadala next to its webhook intake
  (`serve --listen <host:port> [--hook <host:port>]`), and runners and
  editors dial it. The service runner of the workstation is the Unix user
  `zeughaus` (formerly `zeughaus-ci`), installed by
  `deploy/install-runner-user.sh`.
- CI artifacts are not retained: a set lives on the runner that made it
  until the last job that needs it has ended, then the CI tells that runner
  to delete it (`DropArtifacts`, and at each enlist for sets no pending job
  needs). A job on another runner gets the set relayed through the CI,
  which streams it without a copy on its disk and makes the job wait for the
  producing runner like for its own. The consumer's `<run>/inputs` goes when
  its run ends, or when the debug shell of a failed run exits, and a
  Windows VM's guest run directory with it. `KEEP_ARTIFACTS` on both sides
  is gone. The enlist protocol is major 2: CI and every runner must be
  updated together. Old `ci/pipelines/<repo>/<n>.artifacts/` directories on
  the CI are no longer read or pruned and can be deleted by hand.
- `zeughaus-ci check` places every job against the state directory's
  `ci.toml` when there is one, so `when_busy = "freeze"` on a host job (a
  `platform` or `machine` that is a runner) is refused there and not only
  when a pipeline is set up; without `ci.toml` it warns about each `freeze`
  job without an `image`.
- A CI channel tab is a list of pipelines, one row each: status glyph, number
  and commit subject, branch, commit and actor, each failed job's cause line,
  duration and age, and while closed one glyph per job. The newest and the
  running pipelines are open with their jobs as compact cards, `Rerun` and
  `Cancel`, and every failed job's log excerpt with `Open log`; a press on a
  row opens or closes it. The card whose log is open is tinted, waiting jobs
  are amber. Channel tabs are titled with the channel alone, the Runners tab
  shows a kind glyph, a state dot and `n of m online`. Status in the CI views
  is a codicon glyph as well as a colour.
- The command palette has two-line rows of one height (title, then the
  description), a full-window scrim and a soft shadow, and says when nothing
  matches; the status bar drops its pipes, counts the focused graph's nodes
  and edges only while a graph is focused, and gets its plurals right; an
  empty graph says how to add a node.
- Runner sections are labelled with the host alone, adding the port (or the
  start of the key) only where two runners share one host. The tab tree's
  chevrons and close buttons are codicons, and a locked group no longer
  says `locked`.
- Secondary text keeps at least 4.5:1 contrast in every theme: in light
  themes it was as faint as 2:1.
- Escape closes the log beside a CI list when no palette, rename or drag
  takes it first. A job card says what a skipped or waiting job waits for
  without repeating the pipeline's number.
- A node the palette spawns goes to the nearest free spot around where it
  was asked for, right of it first, instead of a header's height down the
  diagonal over the last one's pins.
- Terminal panes keep 8 px between the grid and the pane's sides and 4 px
  above and below. The window's minimize, maximize (restore while
  maximized) and close buttons and the tab bar's placement toggle are
  codicons; the toggle shows where the tabs go and says so on hover.
- Up and Down move the command palette's selection and keep it in view;
  with the palette closed they walk a CI list in front (the row under the
  cursor is outlined) and Enter opens or closes that pipeline.
- A CI view says when the CI does not answer (an error, or no report for
  15 s) and that what it shows is the last report, instead of showing stale
  runners and pipelines as current.
- The status bar names a failing node only while a graph is focused, behind
  an error glyph instead of `ERROR:`, in a colour that reads on the chrome.
  Sidebar labels end in an ellipsis at 18 characters instead of a glyph cut
  at the sidebar's edge.
- The editor draws its chrome in the bundled ComicShannsMono Nerd Font
  Propo (Nerd Fonts v3.5.1, MIT and SIL OFL 1.1, licenses in
  `zeughaus/assets/fonts/`), the same face on every machine, in the browser
  and headless; its icons come from the same face at their own width, so
  the browser editor shows them too instead of words. The terminal face is
  the v3.5.1 Mono variant.
- A CI channel lists the events still waiting for a pipeline (behind a
  running one of the same ref) as `Queued` rows on top, with how long they
  have waited; a rerun shows up there at once. New `queued` in the CI
  overview. In front of a CI list `R` reruns and Shift+`C` cancels the
  pipeline under the cursor (the newest without one), `L` opens the log of
  its first failed job; the buttons' tooltips name the keys.
- An idle editor wakes once a second instead of ten times: the poll that
  commits settled settings edits runs every 100 ms only while an edit waits.
- Dependencies: weida 0.1.0-alpha.7 (bounded fan-out and per-peer state,
  zeroized key PEMs, rustls 0.23.46 for four TLS advisories), `ureq` 3,
  `rfd` 0.17, `shlex` 2, `pollster` 1, `toml` 1.1 and every other crate at
  its newest compatible release. `wgpu` stays at 27, the one iced 0.14
  draws with.

### Removed

- SpacetimeDB: the `zeughaus-sync` and `zeughaus-module` crates, the
  `zeughaus-store` unit, `join <host/database>` on both binaries and the
  palette's "copy session token". Graphs stored there are not migrated.
- `zeughaus-runner ci check|plan|run|status|log|forge-check|secrets-check|hook|replay`:
  the CI is `zeughaus-ci`, and a transcript is a fed terminal session on its
  own `/mux` instead of a `ci replay` terminal of a runner. A runner no
  longer has `ci.toml`, pipeline queues and records, the webhook
  intake, `/ci` or a scheduler; `deploy/install-ci.sh` and the
  `deploy/ci/zeughaus-ci-runner.service`/`zeughaus-ci-hook.service` units
  are gone.

### Fixed

- A terminal resized between two lines of a child's output no longer
  misplaces the next line. WezTerm's rewrap moved a cursor waiting in
  column zero to the end of the row above (grid grew) or onto it (grid
  shrank), so a plain log printed its next line's first letter at the right
  edge and wrapped the rest (`ase 552 ok`), or over the previous line. The
  cursor now stays in column zero; a shell repainted its prompt on
  `SIGWINCH` and never showed it.
- With the tab bar on top, tabs that do not fit are reachable: a thin
  scrollbar shows the overflow, the wheel scrolls the bar sideways, and
  the bar scrolls the active tab into view whenever it changes (also on
  `Ctrl+PageDown`/`Ctrl+PageUp`).
- systemd-oomd no longer takes every shell down with the runner: under a
  systemd user manager the runner starts each terminal's shim in a
  transient scope of its own (`systemd-run --user --scope`), so an OOM
  kill hits the one terminal using the memory. Shims started before the
  update stay in the runner's unit until they exit.
- The editor no longer panics when a terminal switches between the primary
  and the alternate screen while scrolled back, or is scrolled or resized on
  the alternate screen after scrollback was evicted: the two screens number
  their rows independently, so each switch now starts a new terminal epoch
  and the runner sends a fresh head instead of a delta.
- The editor shows its icon on macOS: an app reads it from the `Info.plist`
  of its bundle, so a binary run outside one (`cargo run`) now hands the
  mark to AppKit itself, once the window is open.
- Shift+Enter in a terminal sends a line feed instead of the carriage
  return of Enter, so a prompt such as omp's or Claude Code's breaks the
  line instead of submitting.
- A terminal pane that grows because a split was dissolved (a pane dragged
  out into the tab bar) or because its tab came to the front now resizes
  the terminal at once, instead of only at the next window resize: the pane
  compares its grid with the size the runner reports, not with a memory
  iced may have handed over from another pane.
- A runner whose endpoint cannot be bound (a `--feed-addr` on WireGuard
  before `wg0` is up at boot) exits and is restarted by its unit until the
  address exists, instead of running on without an endpoint: it showed as
  connected in the editor while owning no graph and no tab section.
- A runner refuses to start on a state directory another runner serves
  (`<state-dir>/runner.lock`): it reattached the first runner's shims, took
  their terminals from it and left them unreachable when it exited.
- `zeughaus-runner --help` and unknown arguments print the usage instead
  of starting a runner.
- A failed run's terminal leaves the `Triggered` group for the detached
  list (attach it from the palette to look) and closes when the shell that
  followed the failure ends, also for runs a previous runner recorded; CI
  debug shells no longer sit in the tab bar.
- Two jobs on one runner that need the same job's artifacts no longer
  download into the same temporary tar, where the first to finish removed
  the other's file.
- An OSC 8 link whose URI contains `;` opens whole instead of cut at the
  first `;`: `third_party/` follows wezterm to e2a98e1b, which also fixes
  `zeughaus-wezterm-escape-parser` (now 0.1.1) building without `std`.

## [0.1.0-alpha.1] - 2026-09-26

First release on crates.io, licensed MIT OR Apache-2.0.

### Added

- The editor (`zeughaus`) and the runner (`zeughaus-runner`), with the crates
  they share: `zeughaus-core`, `zeughaus-runtime`, `zeughaus-sync`,
  `zeughaus-link`, `zeughaus-mux`, `zeughaus-terminal`, `zeughaus-theme`,
  `iced_tabs` and `iced_terminal`.
- The plugins `zeughaus-transform`, `zeughaus-flow`, `zeughaus-graph`,
  `zeughaus-ml`, `zeughaus-llm`, `zeughaus-capture`, `zeughaus-db`,
  `zeughaus-record` and `zeughaus-job`.
- `third_party/`: the wezterm crates the terminal engine is built on, at the
  pinned wezterm revision, published as `zeughaus-wezterm-term`,
  `zeughaus-termwiz` and the other `zeughaus-*` packages they need.

### Changed

- `iced_tabs` depends on `iced_widget` instead of the `iced` umbrella crate,
  so it builds on its own without a windowing platform feature.
- `weida`, `iced_palette` and the wezterm crates resolve from crates.io
  releases instead of git revisions.

[Unreleased]: https://github.com/tuco86/zeughaus/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/tuco86/zeughaus/releases/tag/v0.2.1
[0.2.0]: https://github.com/tuco86/zeughaus/releases/tag/v0.2.0
[0.1.0-alpha.1]: https://github.com/tuco86/zeughaus/releases/tag/v0.1.0-alpha.1

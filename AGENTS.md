# Agent instructions for Zeughaus

## Project Overview

Zeughaus is a visual dataflow workbench built on iced and iced_nodegraph. A
graph of nodes -- transforms, screen capture, SQLite schemas, LLM
conversations, Keras models, recordings -- is edited collaboratively and
executed on the user's hosts: a worker per user executes the graphs, and
each host's daemon keeps the terminals its editors share.

**Architecture**: `DESIGN.md` is the one architecture document. Read it
before changing how the processes talk to each other, how values travel, or
how a node is configured. Everything above its "Not built" section describes
the code as it is.

**Status**: working. Editors reach each host's daemon over weida; each
user's worker holds and persists its own graphs, and editors edit them
through it. Collaborative
editing, live values, video feeds, subgraphs, drawn database
schemas, Keras export, recordings and terminal panes are in use. The browser
build of the editor compiles and edits locally (it reaches no host yet).

## Workspace Structure

```
zeughaus/              # binary: the iced editor; edits the graph and views results, never executes
zeughausd/             # binary: `serve` is a host's daemon (host key, routing, the users' workspaces and activity; starts workers and shims as their users), `worker` a user's process (executes the graphs, runs jobs, maintenance, the CI jobs it is assigned and agent sessions), `shim` one terminal (PTY and kraxn recorder); `install` writes a host's profile, `update status|rollback` and `version` report and undo updates; `timeout` and `image-lock` wrap a CI job's programs
zeughaus-cli/          # binary `zh`: the command line for a person or a script, noun then verb: `host`, `term`, `node`, `worker` find hosts and drive their terminals and workers; `ci`, `repo`, `pipeline`, `job`, `state`, `ticket`, `claim`, `ask` ask the CI; `session` describes and opens agent sessions and holds the plan/master sessions and work shells a worker opens; `secret` reads and writes a terminal's secrets in OpenBao; `maintenance`, `checkout`, `claude`, `version`, and `release` makes and checks signed bundles
zeughaus-ci/           # binary: the CI service; schedules pipelines onto enlisted runners, webhook intake, manual-run uploads, routes editors to the hosts parked at it, archives the logs of jobs and agent sessions; follows a release channel itself (`install ci`, `update`, `version`)
zeughaus-blobs/        # artifact sets by content: manifests of files by BLAKE3 root, the CI's compressed blob store and the workers' raw caches, materialization, sweeping
zeughaus-update/       # the self-updater zeughausd and zeughaus-ci share: signed manifest, fetch, preflight, install with `.previous`, trial and rollback, and the helpers of the `install` profiles (`host`)
zeughaus-core/         # Ty/Typed/Value, pins, ExecutableNode/DomainPlugin, settings, scalar wire encoding, graph document types
zeughaus-runtime/      # GraphExecutor: topology, node instances, edge cache, dirty set, async work, node errors
zeughaus-link/         # what travels over weida: the worker's paths (graph, feed, events, snapshot, triggers, runs, hold, projects), routing frames (`route`), the daemon's local API (`daemon`), activity, the CI view, the worker<->CI enlist protocol, the `/manual` upload of working-tree snapshots and the credentials every end presents
zeughaus-route/        # routed exchanges: the pool of parked exchanges, the front, the parking side, splicing, kraxn dials through a route, and `client::Routes`, the route an editor or `zh` takes to a host
zeughaus-workspace/    # a host's workspace on the wire: stable ids, tabs, groups and pane trees, the bounded codec of the `/workspace` control exchange (pure, wasm too)
zeughaus-transform/    # plugin: 35 math/logic/string/trig nodes, constants, Display
zeughaus-flow/         # plugin: Hold (event -> state), Button (manual event), Timer (the clock a source needs), All (fan-in)
zeughaus-graph/        # plugin: Subgraph container and its Input/Output boundary nodes
zeughaus-ml/           # plugin: Keras layers as nodes -> exportable functional-API code
zeughaus-llm/          # plugin: Conversation nodes against an LM Studio endpoint
zeughaus-capture/      # plugin: Screen Capture (xdg-desktop-portal on Wayland, scrap otherwise)
zeughaus-db/           # plugin: Database container, Table, Insert, Query, SQL; schemas drawn in the graph (SQLite)
zeughaus-record/       # plugin: Recorder (frames + values to disk) and Player (the same dataset as a source)
zeughaus-job/          # plugin: Job (a process in a terminal of the worker's user, an exit record and artifacts per run under the state dir) and the ProcessHost trait the worker implements
iced_tabs/             # the tab tree the workspace shell uses: host sections, groups, drop markers; `scroll`, the thin self-hiding scrollable every editor view uses
zeughaus-theme/        # the editor's theme: iced theme paired with a terminal colour scheme, catalogs for every widget (iced_kraxn's too), bundled pack, WezTerm scheme parser
vm/win11/              # scripts: headless Windows 11 guest under QEMU/KVM, the `win11` machine of tuco-pc's `zeughaus` runner (boot, toolchain, per-boot prepare.ps1); toolchain.ps1 also provisions a Windows runner host
deploy/                # bootstrap.sh (downloads, checks and runs a build's `install <profile>`), setup-system.sh, setup-sadala.sh, setup-windows.sh (the one-time part of a host); zeughausd.service (the root daemon's unit), desktop/ (the user unit), the desktop entry template, macos-app.sh and the bundle's Info.plist; runner/ (ssh config, enlist.toml.example) and ci/ (CI unit, ci.toml.example, openbao.sh), macos/ (launchd agent), windows/ (host setup, bootstrap.ps1, maintain.toml)
sim/                   # podman simulation of the stack: hosts behind NAT, a CI and a headless editor (`up.sh`, `run.sh <scenario>|all`, `down.sh`)
omp-plugin/            # the zeughaus omp plugin (the skills zeughaus-ci, zeughaus-hosts and zeughaus-secrets + extension), published as the npm package @tuco86/zeughaus-omp; it registers the agents' CI tools and asks the CI over the npm package weida (npmjs.org); fixtures/ holds the texts it shares with `zh`
```

weida (the QUIC transport) is pinned in the root `Cargo.toml` to one commit
(`rev`) of its public GitHub mirror `tuco86/weida` until weida publishes
0.1.0-alpha.22, then exactly to that crates.io release; kraxn-weida pins the
same weida, so a newer weida is a change of both.
kraxn (`kraxn`, `kraxn-fs`, `kraxn-weida`, `iced_kraxn`: terminal
recording, its stores, sessions over weida and the terminal widget) is a git
dependency on its public GitHub mirror `tuco86/kraxn`, pinned to one commit
(`rev` in the root `Cargo.toml`); a newer kraxn is a change of that `rev`,
never a local checkout. The node graph widget is `iced_nodegraph` from
crates.io.

Every crate of the workspace is published to crates.io under the workspace
version; `main` carries the next version with a `-dev` suffix.
`RELEASING.md` is the release checklist, `CHANGELOG.md` the notes.

## Running it

The user's stack is installed, not run from the checkout, and updates itself.
On a Linux workstation `deploy/setup-system.sh` does the root part once and
ends in `deploy/bootstrap.sh system`, which downloads the newest `dev`
build, checks the archive against its `SHA256SUMS` line, unpacks it and runs
its `zeughausd install system`: `zeughausd`, `zh` and the editor
into `/usr/local/bin`, the unit `/etc/systemd/system/zeughausd.service`
(`KillMode=process`, so workers and shims outlive a stop; `reload` =
SIGUSR1), a desktop entry and icon matching the editor's Wayland app id,
linger for every user `/var/lib/zeughausd/zeughausd.toml` maps,
`update.toml` (`channel = "dev"`) and `install.toml`; then it enables and
starts or reloads the daemon. `sh deploy/bootstrap.sh desktop` is the same
for one user without root: the binaries into `~/.cargo/bin` and the user
unit `zeughausd`, a daemon that serves that user alone. After that the
daemon follows `dev` by itself (see Updates below); the checkout is needed
to run the bootstrap and to develop, not to deploy. The editor is started
from the application menu (`Zeughaus`). Logs: `journalctl -u zeughausd`
(`--user` for the desktop profile); a root daemon's workers and shims log to
their user's journal.

By hand, two processes, in this order:

```
cargo run -p zeughausd -- serve # this user's daemon; it starts the worker (holds and executes the graphs) and the terminals' shims
cargo run -p zeughaus           # editor; start as many as you like
```

Never next to the installed unit: a second daemon on the same state
directory refuses to start (`another zeughausd serves <dir>`), and so does a
second worker on the same state directory (it holds
`<state-dir>/runner.lock`).

A user's daemon keeps `host.pem`, `local.json`, its socket `sock`,
`zeughausd.toml` and `users/<user>/workspace.json` in
`<state-dir>/zeughausd/`; a root daemon keeps them in `/var/lib/zeughausd`
and its socket in `/run/zeughausd/sock`, the Windows service `zeughausd`
in `%ProgramData%\zeughausd` with the pipe `\\.\pipe\zeughausd`. The user's
state directory (`--state-dir`, `ZEUGHAUS_STATE_DIR`, else
`~/.local/state/zeughaus`, `%LOCALAPPDATA%\zeughaus\state` on Windows) holds
the worker's graphs in `graphs/<id>.zgh` (one file per top-level graph), its
runs and `enlist.toml`, and `client.pem`, the key the user's editor and
`zh` present. An editor reaches this machine's daemon through its
`local.json`, another host directly through `remotes = [..]` of
`<state-dir>/zeughaus.toml` (`weida://<fingerprint>@<address>/` for one of
the daemon's `listen` addresses) or through a CI of `ci = [..]` beside it,
which lists the hosts parked at it. An editor on another machine gets in
through an `[[allow]]` entry of the host's `zeughausd.toml` (`key`, the
fingerprint of that editor's `client.pem`; `user`; `access`, `control` or
`view`), read at the daemon's start and reload. An editor without a host
edits a local scratch graph and shows no values.

In the editor: `Ctrl+Space` (on macOS also `Cmd+Shift+P`) opens the command
palette (spawn nodes into the
focused graph pane, save/load one graph as a `.zgh` file, auto layout, pick a theme,
split or close the focused pane, attach or close a job's
terminal, hold or release a runner, `Project / Open <name>`), and
`Ctrl+PageDown`/`Ctrl+PageUp`
switch to the next or previous tab, also from a terminal, whose child no
longer receives them. The window draws its
own titlebar; the button in its corner moves the tab bar between the top and
the left edge. Theme, tab bar placement and the open projects persist in
`<state-dir>/editor.toml`; WezTerm colour schemes dropped into
`<state-dir>/themes/` appear as themes. The tab bar holds every connected
host's tabs and groups without section headers (plus `Local` without a
host, or `Not running` for graphs no host's workspace shows); a tab or
group of a host other than this machine's carries its glyph (the
`device=` label of a runner of it in `ci.toml`: laptop, desktop, media,
server). The toolbar's terminal, graph and folder glyphs open a shell, a
graph or a group on this machine's host, the choice beside each on another
host. After them the
`Projects` section has one locked group per project the user opened (the
search glyph beside `Projects` searches the projects on the Overview) or
that a host has a project group for: its header shows a terminal glyph
that brings its work shell in `~/work/<origin>` to the front (dim while
there is none: then it opens one on this machine's host, cloning the
checkout first), then the dev, nightly and release channels in the colour
of their newest pipeline (a press opens the channel as a tab of the
group), and its tabs are the project's Board, its work shells, its
masters, its plan sessions and the opened channels; closing the group
hides it until it is opened again or a new tab of it appears. A worker
lists the projects
(`/projects`): what the forges of `[projects]` in its user's
`zeughaus.toml` let the user push to
(`primary`, `[[projects.forge]]` with `kind = "forgejo"`/`"github"`, `url`
for Forgejo and `token` as an argv such as `["get-secret", "..."]`) and the
checkouts under the work root. A chip at the right end of the status bar
(`N need you`, `M working`, `CI`, or `Notices`, with the number of notices;
also "CI / Open page" in the palette) opens the
Overview: `Needs you` and `Working` (agents that wait or work, tickets
awaiting review, failed channels and sessions, running channels and
sessions; a row's terminal docks read-only beside the list and Enter or a
click brings its tab to the front), the projects with a search and
`Refresh`, and each CI's runners (under the chosen one the activity of its
user on its host, when this editor reaches it). A project's Board shows its
channels as a rail of pipeline
dots over the columns PROPOSALS, REVIEW, RUNNING (the queue below a
`queued` separator) and DONE, with the
lanes PLANNING and STARTING between them while a ticket is planned or a
master starts: `h`/`l`
and `j`/`k` (or the arrows) move between cards, Enter or a press opens a
ticket's popout in any state (a plan session without a ticket brings its
tab to the front); a card's session line, its `after #n` and included
tickets and its held pipelines are links; `a`, `r` and `p`
approve, dismiss and release for planning; `New ticket` writes one. The
popout lies over the workspace (Escape or the scrim closes it): the
ticket's actions, its proposal (`Edit` while open or ready), its plan in
sections that are folded, deleted or annotated with an overall note for
`Refine`, its comments (any state; the next plan session and a Refine read
them) with a box for a new one, `Re-evaluate` (the CI's `[advice]` model
suggests keep, dismiss, merge, plan or rewrite with a reason, kept on the
ticket until it changes), and a side column with its state, `Runs on`, links (`depends
on`, `related`, added by `#n`), the tickets it includes, its sessions and
who holds it. The Board of a project no CI builds
shows the plan the first CI's `[advice]` model writes for it from the
facts this machine's worker gathers (the skills installed there among them;
`Ask again` asks past the CI's kept answer): a small Markdown document
whose `# ` title and text say what the project is and where it stands,
and whose `## ` sections are cards. A press chooses or drops a card (a
heading ending in `(optional)` starts dropped), its chip switches its
ticket between `review` and `runs through` (its plan is approved as it
arrives). Below them the preview lists what `Onboard with N tickets` files
in one step: the onboarding request, already approved, and one ready
ticket per chosen card with the section as its proposal, each waiting for
the one before; they start once the CI has joined the repository. A channel
lists its pipelines one
row each, newest on top and open with its jobs, a cable animating while its
artifact set moves, failures with their cause and log excerpt, `Rerun` and
`Cancel`; pressing a job opens its transcript read-only in a tab of its own
(`#<n> <job>`) right after its channel's tab, live while it runs, or brings
that tab to the front; closing the tab closes the transcript. Up/Down or
j/k and Enter walk and open a list, `r`,
`Shift+C` and `l` rerun, cancel and open a pipeline's log; Escape closes
the Overview. Channels come from
`.zeughaus-ci/channels.toml`. Closing a graph's tab
deletes the graph. Double-clicking a
tab or a group's name renames it; a tab that shows one graph renames the
graph. A container node's `open` opens its contents in a tab. With the bar
on top or at the left, tabs are dragged into and
out of groups, onto another tab's content to split it, and a pane of a split
tab is dragged by its grip back into the bar; a tab dropped on a tab lands
before or after it by the half under the pointer, and the bar's empty rest
is the end of the last host's tabs. "Pane / Split Horizontal|Vertical" in the palette splits
the focused pane with a terminal, "Pane / Close" closes it and kills its
child (a job's terminal is only detached); `Ctrl+Shift+T` takes control of a
terminal someone else drives, `Ctrl+Shift+C`/`V` copy and paste,
`Ctrl+Shift+Escape` gives the keyboard back to the app (on macOS also
`Cmd+T`/`C`/`V`/`Escape`; left Option is Meta, right Option composes), and
`Ctrl`+click opens a terminal's hyperlink. A
`Job` node runs its
`command` line when its `run` pin fires or it is pressed; its terminal lives
as long as the program (the run ends with the program's exit code) and then
holds the finished log until it is closed, and every run keeps its `exit`
record and artifacts in `<state-dir>/runs/<id>/`. A terminal's log lives in
its shim's memory only: what a closed terminal showed is gone, unless it was
a CI job or an agent session, whose log the CI archives. A shell or agent
session whose child exits closes by itself (`close_on_exit` in
`<state-dir>/zeughaus.toml`: `always`, the default, `success` or `never`).
Every terminal of a user is reported on its host's `/activity`.
`zh node trigger [--host H] [--user U] <node-id> [payload]` and
`zh worker hold [--host H] [--user U] on|off` do the same from a script,
against a user's worker (this machine's host and the own user by default);
a triggered run's terminal lands in that user's locked `Triggered` group, a
plan session's, a master's and a project's work shell in the user's locked
group of its repository's origin; such a group exists only while it holds a
tab, and closing a tab there ends its run or session. A CI job's terminal
is detached; its transcript is read through the CI.

Every omp in a zeughaus terminal (`ZEUGHAUS_TERMINAL` is its id) reports
its state through the zeughaus omp plugin as the terminal user variable
`zeughaus_agent` (idle, working, waiting, asking, review, failed); the
host's daemon reports it with the terminal's activity and drops it once the omp
process is gone. The tab shows it as a glyph of its role (person: the
user's own session, lightbulb: plan session, rocket: master) in the
state's colour. The plugin also draws `#12` and `#weida-12` in an agent's
replies as `zeughaus-ticket:` links (with omp's extension reply renderers
on); picking one sets the user variable `zeughaus_show`, which the editor
finds in the terminal's output: the editor that holds the terminal's lease
(or a read-only view the user looks at) opens that ticket's popout.
Commits of a session working on a ticket get `Ticket: <repo>#<n>` and
`Omp-Session: <id>` trailers. Notices replace desktop notifications: the
status bar's chip counts them in the colour of the worst, and the pointer
on it opens them in a popout above it ("Notices / Show" in the palette pins
it until Escape or a click outside; severity, title, body, age; a pinned
one stays until dismissed or resolved, the others go after 60 s). An agent
that waits for its user and is not looked at, a CI alert, a failed session
and a terminal's own notification (OSC 9/777) raise one; a click on its
title opens what it is about.

Back and Forward walk the places the window showed (a tab, a CI view, the
ticket popout over either) with the mouse's thumb buttons, the arrows left
of the minimize button or "Navigate / Back|Forward" in the palette. The
places form an undo tree (`zeughaus/src/history.rs`, at most 100): a new
place after a Back branches off and keeps the old way forward, and the
History button beside the arrows ("Navigate / History") draws the tree as
a git-style graph whose rows jump there. A place passed within 750 ms is
not kept, and the tree survives the editor's SIGUSR1 restart.

The zeughaus omp plugin (`omp-plugin/`) gives an agent in omp the CI and
manual job runs as tools it registers itself (`omp-plugin/src/tools/`).
They dial the CI that `$ZEUGHAUS_CI` names, else the first `ci = [..]` of
`<state-dir>/zeughaus.toml`, else the `ci` of its `enlist.toml`, with
that directory's `client.pem`, so the agent is the same principal as an
editor there; without either every tool answers with what is missing.
`ci_status`, `ci_pipelines`, `ci_pipeline`, `ci_log`, `ci_rerun`
and `ci_cancel` read and control the CI's channels, pipelines and job
output (`ci_log` shows the last lines or the line ranges asked for, each
with its number and, on request, the seconds since the job's first
output); `ci_wait` waits until a pipeline (by number, or by the sha of
the commit just pushed) or one job of it has settled, and answers early
when a running job reaches a multiple (1x, 2x, ...) of its expected time
(the median of its last 5 successful runs at that place for that kind of
event, at least 60 s, or the call's `expected_minutes`) with its last
lines and the other jobs on its machine; the agent decides to wait on or
`ci_cancel`, and the CI stops a job only at its `timeout_minutes`;
`ci_timing` says where
a pipeline's time went (for each job when it was assigned, started and ended
after the pipeline was created, its staging time and the inputs that moved
to it) or, for one job, which lines of its output the longest pauses follow,
from the time each row of the job's archived log got its text. `run_jobs` snapshots
the checkout of the current directory (its commit, the changes to it and
the untracked files that are not ignored) and the sibling checkouts its
Cargo path dependencies point to, uploads them to the CI as git bundles
with the names of jobs of the repository's pipeline, and answers as
`ci_wait` does once that manual pipeline has settled, or with how to
continue with `ci_wait`. `ci_repo` says which repository of the CI the
checkout is (by its origin), whether its default branch and `HEAD` are
green, and every job of its `.zeughaus-ci/` with the runner and place it
runs at; in such a checkout `repo` can be omitted from every other tool,
and `ci_wait` without a number or sha waits for `HEAD`. `ci_state` lists
the job state stores of a repository (`state = [..]` in a job header: data
the CI keeps for a job from one pipeline to the next, the 3 newest versions
each, under `<state-dir>/ci/state/`), `ci_state_get` downloads one version
into a directory and `ci_state_delete` removes a version or a store.
`docs`, `doc_read`,
`proposal_write`, `onboard_request` and `plan_done` read and write the
repository's tickets and onboarding requests (below). `ci_repo`
also checks the repository's setup (hook deliveries, the bot's push access,
its secrets and grants). `run_jobs` and `ci_state_get` run `zh job run` and
`zh state get`, which hold the git bundles, the `/manual` upload and the
materialization of a state version; every other tool asks the CI itself.

`zh` (package `zeughaus-cli`) is the command line for a person or a
script, noun then verb: `host`, `term`, `node`, `worker`, `maintenance`,
`checkout`, `ci`, `repo`, `pipeline`, `job`, `state`, `ticket`, `session`,
`claim`, `ask`, `claude`, `secret`, `release` and `version`; `zh --help` and `zh
<noun> --help` describe every command with its output, exit codes and an
example. The agent tools are its commands too, with the same texts: `zh ci
status`, `zh repo show [<path>]`, `zh pipeline
list|show|find|wait|timing|rerun|cancel|run|responsible`, `zh job log|run`,
`zh state list|get|delete` and `zh ticket
list|read|propose|onboard|done|reevaluate|write-plan`. `zh pipeline wait`
waits up to `--limit-minutes` (240 by default) for a background wait. The
global options are `--state-dir <dir>`, `--ci <url>` (the CI to dial,
before `$ZEUGHAUS_CI`) and `--json`, which prints one JSON value instead of
text; CI commands take `--repo` (without it, the repository of the checkout
at the working directory), host commands `--host` (alias, fingerprint or
address) and `--user`. Results go to stdout; messages and `error:
<message>` (with a `hint:` line) go to stderr. The exit codes are one
table for every command: 0 done, 1 failed, 2 usage, 3 not found (also: the
origin is no repository of `ci.toml`), 4 no answer (no CI or host
configured, unreachable, refused, timed out), 5 a waited-on job is late.

The plugin speaks the CI's `/ci` API over `weida` from npmjs.org
(`client.ts`, with the state directory's `client.pem`) for its tools, its
session context, its push watch, claims, asks, `submit_plan` and
`/zeughaus save`, and renders what `zh` prints around the
replies (`text.ts`; the cases in `omp-plugin/fixtures/` hold both sides to
the same text, and a change to one of those Rust texts changes the
fixture and the port). It runs `zh` only for `run_jobs`, `ci_state_get`
and `claude login|status`. The package is `@tuco86/zeughaus-omp` in the Forgejo npm
registry: a push to `main` whose `omp-plugin/package.json` names a version
the registry does not have yet publishes it (jobs `check-omp-plugin`, which
runs with every build, and `publish-omp-plugin` in the `dev` channel, with
`FORGEJO_NPM_TOKEN`); the
dotfiles install it on every host and keep it at the newest version
(wohnzimmer through the `zeughaus-omp` task of
`deploy/windows/maintain.toml`). `weida` carries prebuilt addons for
linux-x64, linux-arm64, darwin-arm64 and win32-x64; `@tuco86/zeughaus-omp`
itself still resolves through the `@tuco86` scope mapping to the Forgejo
registry.

Asks: in a master or a plan session (`ZEUGHAUS_PLAN` or
`ZEUGHAUS_PLAN_SESSION` set) the omp plugin shadows omp's `ask`; every
other omp, a work shell's included, keeps omp's own. The
native dialog stays open while the plugin posts the same questions for the
terminal (`AskPost`, with the repository and ticket the session works on)
and polls them every 2 s (`AskPoll`, which renews them); the CI keeps open
asks in memory only (`Book.asks`) and drops one not polled for 30 s, and a
restarted CI is answered by posting again. An editor shows an open ask in
Needs you (beside the agent's docked terminal when the agent has a row)
and in the popout of the ticket the asking session works on; its `Send`
answers it (`AskAnswer`), and the plugin closes the terminal's dialog and
returns what omp's own ask would have. An answer in the terminal first
stops the polling and drops the ask (`AskClose`); `zh ask post <file>` and
`zh ask close` do the same for a script. omp's plan review in a plan session
stores the plan on its ticket, as `submit_plan` does, and ends the
session; a failure to store it leaves omp's own review open. Any other omp
keeps omp's own review; `/zeughaus save` stores its plan as a ticket in
review by hand.

Claims: the CI keeps who is responsible for a ticket or a pipeline as
leased claims in `<state-dir>/ci/sessions.json` (`Book.claims`). A claim
is held by an agent's terminal, `ZEUGHAUS_RUNNER` (the runner's name the
CI gave its worker, set in every terminal of that user) and `ZEUGHAUS_TERMINAL`;
its holder's CI session names it. It lives while it is renewed within 300
s (`zh claim renew`, the plugin's heartbeat every minute), and goes with its
session's end, `zh claim release`, a later succeeded pipeline of its channel (a
pipeline claim) or its ticket being done, dismissed or merged. `zh claim take`
takes one or says who has it; the plugin's tools claim every pipeline they
start or wait on, and `ci_pipeline`, a failed `ci_wait` and `zh pipeline
responsible` name who is responsible for a failure: the holder of the
earliest earlier pipeline of the channel that failed one of the same jobs,
else the holder of the pipeline itself. It only informs; the CI opens no
plan session for a ticket someone holds. The omp plugin claims a
plan session's ticket, the tickets a plan executed from omp's own review
includes and the pipeline its push watch follows, and releases them when
its session ends. The editor shows claims on the Board (a held ticket in
the PLANNING lane, a ring on a held pipeline's dot), in the popout and on a
failed pipeline's row; a click brings the holder's tab to the front.

Tickets: the CI keeps them per repository in
`<state-dir>/ci/docs/<repo>/<n>.json` (numbers shared with onboarding
requests, never reused), one number from proposal through plan to
execution, and migrates proposals and plans stored before tickets at its
start. A ticket is `open` (a proposal: `proposal_write`, `New ticket`),
`ready` once the user releases it with `Plan`, `planning` while its plan
session runs, `review` once the plan is stored, `approved` in the editor,
`in_progress` once the CI starts a master for it, then `done`
(`plan_done` with the master's final report, which the ticket keeps and
`doc_read` and the popout's `Report` tab show; a master that stops with
its ticket in progress leaves its last assistant text from its transcript
there instead); it leaves as `dismissed`, or as `merged` into the ticket
whose plan includes it in an `Includes: #3, #5` line under its title,
which it then follows (done with it, `open` again when that plan is
discarded or dismissed). Tickets link to each other: `depends on` (neither
its plan session nor its master starts before the target is done or
dismissed; a link that closes a cycle is refused) and `related`. A plan
names the machines its work needs in a `Runs on: <selector>[;
<selector>]` line under its title (one label selector per machine, the
first hosting the session, the others reached over ssh; editable in the
popout while the ticket is open, ready, in review or approved). A CI job of
a repository with `agent_sessions = true` in `ci.toml` requests a session
by writing a plan (at most 32 KiB) to `$CI_OUTPUT/agent-session.md`, on any
exit status: the CI files it as an approved ticket with source `job.<job>`,
unless a ticket of that job with the same plan is still in review, approved
or in progress, and says so in the job's note; manual runs file none. A
failed nightly of a repository with `nightly_repair = true` files a round
of tickets that run through (sources `nightly.<n>`): one per platform its
failed jobs ran on, `Runs on: os=<os>,arch=<arch>` when a session host has
it (else their runner, else anywhere), jobs failing the same way on
several platforms sharing one, and a last unplaced ticket that depends on
them and queues the nightly again (`nightly.<n>.rerun`); none while a
round is unfinished, none after three rounds without a nightly that
succeeded. Each
change is announced as `CiDocs` on `/events`. An onboarding request
(`onboard_request`, kind `onboarding`) is how a project outside `ci.toml`
asks to join: it gives the
pending repository a directory, a Board and an inbox for tickets at
once; it is `open`, `approved` on its Board, then `done`, or back to
`open` with a note naming the failed step, or `rejected`. The CI's
onboarding worker (every 2 s, `[onboarding]` of `ci.toml`) adds the bot as
a collaborator and the push hook on Forgejo with `admin_token`, stores a
generated `<NAME>_WEBHOOK_SECRET` in OpenBao, writes
`ci/onboarded/<name>.toml`, reloads the configuration in place and queues
the first push pipeline. The configuration is one swappable snapshot:
SIGHUP (`systemctl --user reload zeughaus-ci`) re-reads `[repos]` and
`ci/onboarded/`, and refuses any other change. `[claude]` of `ci.toml`
(`account`, the only email that may sign in) is the Claude subscription
the CI holds, in place of
omp's `/login anthropic` on every machine. A sign-in is the normal OAuth
flow of Claude Code's client on the owner's machine: `zh
claude login` (also `/zeughaus claude login` in omp, and the Overview's
Claude row in the editor) asks the CI to start one (`ClaudeStart`; the CI
keeps state and PKCE verifier), opens the browser at claude.ai, takes the
redirect on `localhost:54545` and hands code and state to the CI
(`ClaudeFinish`) over `/ci`, which exchanges them. The CI keeps the
refresh token and the current access token in its own document
(`CLAUDE_REFRESH_TOKEN`, `CLAUDE_ACCOUNT`, `CLAUDE_SIGNED_IN`,
`CLAUDE_ACCESS_TOKEN`, `CLAUDE_ACCESS_EXPIRES`, written back at every
renewal because each refresh rotates it, and read at start, so a restart
renews nothing) and renews the access token two hours before it expires.
A renewal revokes the previous token, so machines keep no copy: omp runs
`zh claude token` (`providers.anthropic.apiKey: "!zh
claude token"` in `models.yml`), which asks the CI over `/ci` for the
current one, and runs it again after a 401. A
sign-in ends about 30 days after it was made; the Overview asks for a new
one three days before, and while the CI is signed out; `zh
claude status` says where it stands. `[advice]` (`model`, by
default `claude-haiku-5-5`; `api`) is the
model the CI asks with that sign-in for a bare project's advice (`CiRequest::Advise` with
the facts an editor's worker gathered on `/projects`): it adds its
Forgejo, platforms, runners and repositories, keeps only settings it can
file, and keeps the answer under `ci/advice/` until the facts or its
configuration change; whether it can onboard the origin at all is its
own answer, not the model's. Sessions run on the runners, dispatched by the CI
(`<state-dir>/ci/sessions.json`, announced as `CiSessions`): every 2 s it
opens a plan session for each ready ticket whose dependencies are done and
that nobody holds (on the runner that wrote its plan after a Refine, else
one its first `Runs on` selector matches), and starts a master for each
approved ticket whose dependencies are done of a repository whose queue is
not paused (`ci/docs/<repo>/paused`, the Board's `Pause queue`) on a free
connected runner with `sessions = true` that its first selector matches,
reserving the `ssh` runners its other selectors match; a runner hosts one
master at a time, so several plans run at once on different runners. The
runner opens `zh session master <repo> --ticket <n>` in a tab of its
repository's group (the ticket's `Open` brings it to the front), in the session's own clone
under `<state-dir>/agent-work/`, never in the user's checkouts (a missing
one is cloned over ssh from the origin in that terminal first): it runs
`omp` with `ZEUGHAUS_PLAN=<repo>#<n>` and the ticket's own session
directory `<state-dir>/agents/<repo>/master-<n>`, resuming the newest
session there whenever there is one, else on `@<plan> <instruction>` in
the master clone `agent-work/master/<origin>`, which it fast-forwards to the
default branch while it holds nothing. `.git/zeughaus-master` in the clone
names the ticket whose master last started omp there; a clone holding
changes or unpushed commits of another ticket, or of none recorded, refuses
the session with the reason, which becomes the ticket's note (also on its
Board card) and a notice. Each time omp exits while the ticket is still
`in_progress` the master starts it again, resuming (three exits within a
minute of the start end it); the ticket stays `in_progress` until
`plan_done`, Requeue or Mark done. A master killed or lost with its runner
puts its ticket back in the queue for that runner to resume; the popout's
Stop ends it for good, and a master that exits by itself leaves its ticket
in RUNNING with a note and a notice. A session that fails to start puts its
ticket back in the queue and keeps its runner from other masters for 5
minutes. A plan session opens
`zh session plan <repo> [--ticket <n> [--resume <file>]]` in the
runner's group of the repository: it brings the plan clone
`agent-work/plan/<origin>`, which borrows the objects of the master clone,
detached to `origin/<default branch>` and runs omp there on the `plan`
model role (`--model @plan`) with `ZEUGHAUS_TICKET=<n>`: the ticket's brief
(its text, links and comments) attached to its first prompt, or after a Refine `omp
--resume <file>` with the review attached (the plan, the review and the
brief when that file is gone). The Board's `Plan session` asks the CI for
a plan session without a ticket (on the editor's own runner when it hosts
sessions), whose plan becomes a new ticket. Every session sees
`ZEUGHAUS_SESSION`, `ZEUGHAUS_RUNNER`,
`ZEUGHAUS_CI` (which the plugin's tools and `zh` dial) and
`ZEUGHAUS_MACHINES` (`name=ssh;...`), and `ZEUGHAUS_OMP` overrides the omp
it runs; `zh session show <id>` describes it, which the
omp plugin puts into the session's prompt. While it runs, a session holds a
shared lock on the clone's `.git/zeughaus-session.lock`.
In every session `plan` starts (`ZEUGHAUS_PLAN_SESSION=<repo>`), the omp
plugin supplies the plan mode instead of omp's: a plan-session system
prompt, a read-only working tree for every agent (`write`/`edit` only to
`local://` and the internal devices, no `ast_edit`), a reminder when a
turn ends without `ask` or `submit_plan`, and the `submit_plan` tool,
which stores the plan on the ticket as `zh ticket write-plan --ticket <n>
--omp-session <file>` does (the session file a Refine resumes) and ends the
session. The user reviews it in the ticket's popout.

A worker also runs the tasks of `<state-dir>/maintain.toml` (`[[task]]` with
`name`, `command` as an argv, `every_minutes` and `timeout_minutes`,
default 30) by itself, one at a time and only while it is idle: each is a
run in a detached terminal that holds its log until the task's next run
starts ("Terminal / Attach" shows it until then), and while it runs the
worker counts as held, so a toolchain update never swaps files under a
build. The file is read every minute, a symlink is
fine, and without it nothing runs. A task that does not end with code 0
raises a notice in every connected editor.
`zh maintenance list` prints each task with its last
result and age from `<state-dir>/maintain/<name>.json`. The wohnzimmer
worker's file is `deploy/windows/maintain.toml`, which the release's `share/`
carries and `install windows` and every update write to the service's
`share\maintain.toml`; `C:\zeughaus\state\maintain.toml` links to it.
A maintenance task sees `ZEUGHAUS_STATE_DIR`, so a task
`zh checkout tidy` works on that worker's state directory. It
asks the CI for its repositories and keeps their
checkouts on the host: the work checkout `~/work/<origin>` with its linked
worktrees and the agent clones. It fetches them, fast-forwards the default
branch of a clean work checkout, removes a cargo `target/` idle for 24 h,
and removes a checkout idle for 72 h (its reflog without tidy's own
`zeughaus-tidy` entries, and its last build) only when nothing would be
lost: no changed, untracked or ignored file, stash, unpushed branch, tag or
HEAD, linked worktree, and for a master clone no plan clone. A clone a
session holds and a `target/` cargo builds in are left alone. `--dry-run`
prints `would ...` and changes nothing; `zh checkout list` prints the
origins, one per line (exit 4 without an answer from the CI).

Every terminal lives in a shim process (`zeughausd shim`, one per terminal,
running as its user) that holds the PTY and the terminal's kraxn recording
in memory, so shells and job runs survive the daemon and the worker. A root
daemon on systemd starts each shim and each worker as a transient unit of
the user's own systemd manager (`zeughaus-shim-<n>`, `zeughaus-worker`):
systemd-oomd kills whole cgroups, and then takes one terminal instead of the
daemon and every shell. `SIGUSR1` makes the daemon save each user's
`workspace.json` and `exec` its binary again; the shims and workers park at
the new process, and tabs and splits come back with their ids. The editor
answers `SIGUSR1` the same way: it saves its window size, tabs, cameras,
selection, node sizes, palette, rename and terminal scroll-back to a restore
file and reopens as it was (not where it was: Wayland does not let a client
place its window).

### CI

CI is its own process, `zeughaus-ci`, that runners enlist into and hosts
park at; it executes nothing itself. On sadala (aarch64 Ubuntu) it runs as the Unix user
`zeughaus-ci` (home and state `/var/lib/zeughaus-ci`) in the user unit
`zeughaus-ci` (`deploy/ci/zeughaus-ci.service`: `serve --listen 10.8.0.1:7444
--hook 127.0.0.1:8686 --https 10.8.0.1:7445`; Caddy there forwards
`https://ci.doodleshnookie.net/hook/<repo>` to the hook, and the HTTPS
listener serves the channel releases a job with `publish = true` leaves,
under the CI's own key). Logs:
`sudo journalctl _UID=$(id -u zeughaus-ci)` on sadala. Repositories, the
runners it accepts and the forge tokens are in
`/var/lib/zeughaus-ci/state/ci.toml` (`deploy/ci/ci.toml.example`);
secrets live in OpenBao (the CI's own in `secret/zeughaus/zeughaus`, read
with the AppRole `zeughaus` that `deploy/ci/openbao.sh`, run on sadala,
seals to the CI user; a job's in `secret/zeughaus/<origin>/shell`, then
`secret/zeughaus/shell`, which the job's runner reads through a wrapped,
single-use job token the CI hands it, and the job's terminal masks in its
log). A user's terminals hold no secret value in their environment: each
gets an OpenBao token of its own, a 0600 file `$ZEUGHAUS_BAO_TOKEN_FILE`
that reads only its documents (a pane's shell the global `shell` document,
a work shell its project's and the global `shell`, an agent session its
project's and the global `omp`), lives 7 days at most and is revoked when
the terminal's program ends; `zh secret list|get|exec|set|delete` uses it
(skill `zeughaus-secrets`). Its binary is
`/var/lib/zeughaus-ci/bin/zeughaus-ci`, owned by that user, and it updates
itself (see Updates). The wrapper
`/usr/local/bin/zeughaus-ci` on sadala runs the binary as that user
(`sudo -u zeughaus-ci` with `--state-dir /var/lib/zeughaus-ci/state`):
`zeughaus-ci run|status|log|forge-check|secrets-check` queues a pipeline,
reads results, a failed job's excerpt and its log, and checks the forge
token and every secret `ci.toml` names. `zeughaus-ci check [DIR]` and `plan
[--dir DIR] <push|tag> <ref>` validate a `.zeughaus-ci/` folder without a service;
`check` also places every job when the state directory has a `ci.toml`.

A runner is one user of a host. That user's worker enlists through the
host's daemon, with an `<state-dir>/enlist.toml`
(`deploy/runner/enlist.toml.example`: `ci` (the CI's pinned URL, the line in
its `endpoint` file), `cpus`, `budget_gb`, `blob_cache_gb` (the artifact
file cache, 8 by default), and the optional tables `[containers]` (podman;
Apple `container` on macOS, see below) and `[machines.<name>]` (a Windows
VM)); the daemon's `zeughausd.toml` names the CI in a `[[ci]]` entry whose
`users` hold that user. The CI pins each host by the fingerprint in the
host's `local.json` and names its runners by host and user:

| host | daemon | runners (user) | installed by |
|---|---|---|---|
| sadala | root, `10.8.0.1:7443` | `sadala` (`zeughaus`) | `deploy/setup-sadala.sh` (also the CI) |
| tuco-pc | root, `system` profile | `tuco-pc` (`zeughaus`: containers, the `win11` VM; the default runner), `tuco-pc-hannes` (`hannes`) | `deploy/setup-system.sh` |
| atik (macOS) | launchd agent `net.doodleshnookie.zeughausd`, log `~/Library/Logs/zeughausd.log` | `atik` | `sh deploy/bootstrap.sh macos` |
| wohnzimmer (Windows 10, LAN `10.0.0.13`) | the Windows service `zeughausd` (LocalSystem), state and log `%ProgramData%\zeughausd`; the worker of `zeughaus` (S4U), its state and log `C:\zeughaus\state` | `wohnzimmer` (`os = "windows"`, builds `windows-amd64`) | `deploy/setup-windows.sh [--setup] zeughaus@10.8.0.12` |

In `ci.toml`, `[hosts.<alias>]` holds a host's `fingerprint`;
`default_runner` names the runner of every job without a `machine` or
`platform`; `[runners.<name>]` has its `host` and `user` (one runner per
host and user), its `os` (`unix` by default, or `windows`), its
`machines` (VMs it boots), `wait_minutes` (15: a job whose runner is
offline is skipped after that, not failed), `labels` (free `key` or
`key=value` labels; the CI adds `runner=`, `os=` and `arch=`), `sessions`
(it may host agent sessions) and `ssh` (the destination a session uses to
reach it). The overview lists each host with its fingerprint, the addresses
it announces, its users and whether it is parked, and each runner with its
host, user and labels; editors find hosts there. `[platforms]` maps a platform
name (`linux-amd64`, `darwin-arm64`, ...) to the runner or VM that builds
it. A job header places a job: `machine = "<runner>"` runs on that runner's
host (`.sh`, `.ps1` on a Windows runner), `machine = "<vm>"` on the VM of
the runner that lists it
(`.ps1`), `platform = "<p>"` the same through `[platforms]` (exclusive with
`machine`), `image = "<image>"` in a container of the default runner, and
neither on the default runner's host. `image` together with `platform` runs
the container on the platform's runner, not on the default runner; a
platform that names a VM cannot have an image. The job sees its platform as
`CI_PLATFORM`. A host that is not in `[hosts]`, a user of it that no runner
names, or a runner whose host is not the configured `os` is refused.
The Windows VM scripts (`vm/win11/`) are
installed under `/usr/local/lib/zeughausd/vm/win11` (written by `install
system` and again by every update) and booted and stopped by the `tuco-pc`
runner.

A repository's jobs at one place share one warm workspace on their runner:
`ci/work/<repo>/host` on the runner's host, `ci/work/<repo>/image-<image>`
in a container of that image, `ci/work/<repo>/machine-<vm>` on a VM.
Pipeline jobs and manual runs build in it one at a time, the oldest first
(by pipeline number, then the job's place in the pipeline); order between
jobs is their `needs`. A checkout fetches, checks out with `--force` and
runs `git clean -ffd`, so ignored files such as `target/` stay.
`daily_cleanup = true` on a `[[channel]]` of `.zeughaus-ci/channels.toml`
whose `on` names `nightly` makes the first job of the pipeline the CI's
nightly round starts in that channel start each place from nothing (`git
clean -ffdx`), once a day, so `target/` does not grow across days; a
nightly queued by hand (`ci_run`) or a rerun builds warm, and `/ci` refuses
the round's actor `nightly` for one queued by hand. The header keys
`context` and `cache` and the former channel key `clean` still parse and do
nothing; `zeughaus-ci check` warns about them.

A manual run executes named jobs of a repository's pipeline from the
uploader's working tree, uncommitted files and sibling path dependencies
included. The uploader sends the CI's `/manual` path (editors'
keys only, wire types in `zeughaus_link::manual`) a `RunUpload` with the job
names and one git bundle per checkout; the upload's `origin` must be the
`url` of a repository of `ci.toml`. The CI reads `.zeughaus-ci/` of the
snapshot and runs the named jobs as a pipeline in the channel a push of the
default branch selects: a need on a job that is not named is dropped, no
job gets secrets, and a job on a Windows VM ends the pipeline as `error`.
Each job runs in the workspace of its place, where the pipeline builds too:
the main checkout is the workspace itself, the siblings are under
`<workspace>/.zci-siblings/<dir>` (`CI_SIBLINGS`), and the bundles stay in
`<state-dir>/ci/manual/<id>/` on the CI until the pipeline ended and reach
the runner on `/artifacts` (`ManualBundle`). A manual run posts no forge
status, raises no red alert and cannot be rerun; `/ci` answers a job's last
lines as text (`Log`) and lists the `[platforms]`.

The Windows runner `wohnzimmer` is the living-room PC, used by someone else
at its console. `zeughausd` runs there as the Windows service `zeughausd`
(LocalSystem; binaries in `C:\Program Files\zeughaus`, which is on the
machine's `PATH`; state, `zeughausd.toml` and log in
`%ProgramData%\zeughausd`) and starts the worker and terminals of the
account `zeughaus` as that account, logged on without a password (S4U: the
account has the right "Log on as a batch job"). Everything of that account
is under `C:\zeughaus`, readable by it and SYSTEM only: `state\` (its
worker's state directory, short for cargo's paths, which
`ZEUGHAUS_STATE_DIR` in the account's environment names), `src\` (the
`bootstrap.ps1` that `setup-windows.sh` uploads), `cargo\` and `rustup\`.
Its WireGuard tunnel `sadala` (`C:\zeughaus\wg\sadala.conf`, the WireGuard
for Windows service) gives it `10.8.0.12`; the firewall admits the service
from `10.8.0.0/24` only. It runs `.ps1` jobs on its host in the worker's
`ci\work\<repo>\host`, has no containers or machines, and updates itself
like the other hosts: the service ends for the restart and its failure
actions start the new binary 5 s later, while the worker and the terminals
run on and park again. A running editor there keeps its build until it is
reopened.

On macOS the runner's container engine is Apple's `container` (Homebrew
formula `container`), not podman. The runner starts its system on demand
(`container system start --enable-kernel-install`) and never stops it; each
job container is a VM of its own that goes away with the job. Its clock can
run behind the host's while files written through the mounts carry the
host's time, so the container gets `CAP_SYS_TIME` and starts the job through
`clock.sh`: it sets the clock to the host's stamp on a file it creates in
the run directory plus 5 ms, and only warns when that fails. The job's
`inputs` are mounted writable, because `container` has no read-only mount.
The runner offers containers only where
`[containers]` is in its `enlist.toml` and `container --version` answers.

Updates: no script builds from a checkout or copies binaries. A host is
bootstrapped once and then follows a release channel itself.
`deploy/bootstrap.sh <profile> [--channel C] [--url U] [--pin P]` (`system`,
`desktop`, `macos` or `ci`; channel `dev`, url
`https://10.8.0.1:7445/releases/zeughaus`, the CI's HTTPS listener, and pin
the CI's key fingerprint by default) downloads the
channel's newest build, checks the archive against its `SHA256SUMS` line,
unpacks it and runs its `install`. It is the only download that is not
signature-checked (it trusts the pinned key of the CI); every later update
is. `deploy/setup-system.sh` (a Linux workstation),
`deploy/setup-sadala.sh [--ci-toml <file>]` (from a workstation, last) and
`deploy/setup-windows.sh [--setup] <ssh-host>` do a host's root-only or
remote one-time part (packages, users, trust, units) and then run the
bootstrap on it; `deploy/windows/bootstrap.ps1 -Archive <zip> [-Channel dev]
[-Service zeughausd]` is the Windows bootstrap, which installs the archive
`setup-windows.sh` downloaded and copied over. Who a daemon serves is its
`zeughausd.toml`, written by hand before the install. Rollout order:
tuco-pc, atik, wohnzimmer, and sadala last, so the CI keeps publishing
throughout.

`zeughausd [--state-dir D] install <system|desktop|macos|windows>
[--channel C] [--bin-dir B] [--from DIR] [--no-service]` writes a profile
from an unpacked release (`--from`, by default the directory of the running
binary), with `zeughausd`, `zh` and the editor side by side in
every one: `system` (Linux, as root) into `/usr/local/bin`, the unit
`/etc/systemd/system/zeughausd.service`, desktop entry and icon under
`/usr/local/share`, the VM scripts into `/usr/local/lib/zeughausd/vm/win11/`,
`deploy/runner/ssh_config` as `/etc/ssh/ssh_config.d/zeughaus-win11.conf`,
`loginctl enable-linger` for every user its `zeughausd.toml` maps and
`systemctl` enable and reload or start; `desktop` (not as root) into
`--bin-dir` (`$CARGO_HOME/bin` or `~/.cargo/bin`), the user unit, desktop
entry and icon, `systemctl --user` enable and reload or start; `macos` into
`--bin-dir` and `Zeughaus.app` into `~/Applications`, the launchd agent
plist, `launchctl kill SIGUSR1` or `bootstrap`; `windows` (as an
administrator) into `--bin-dir` (`C:\Program Files\zeughaus` by default)
and `share\maintain.toml` into `%ProgramData%\<service>` (`--service`,
`zeughausd` by default), the service registered or updated (LocalSystem,
started at boot, started again 5 s after it ended for a restart or failed)
and started, or stopped and started again. Running editors of the
installed binary get SIGUSR1. Every profile also writes `update.toml`
(`channel`) and `install.toml` (`profile`, `bin_dir`) into the daemon's
state directory and prints `[install] <profile> from build <n>`. The
non-binary files come from the archive's `share/`, which holds repository
files at their repository paths; they are not compiled in. `zeughaus-ci
[--state-dir D] install ci [--channel C] [--from DIR] [--no-service]` does
the same for the CI: `zeughaus-ci` into `~/bin` (`/var/lib/zeughaus-ci/bin`),
its unit, restart or start. `zeughausd version` and `zeughaus-ci version`
print `<version> build <n>`.

A daemon or CI follows a release channel by itself when
`<state-dir>/update.toml` exists, and every host does: `channel = "dev"`
(`dev`, `nightly` or `release`). The CI hosts too, so
the safety net is the checks below, not a host left out. It follows the
CI's channel releases of the repository `zeughaus`: a daemon those of the
first `[[ci]]` of its `zeughausd.toml`, over `/releases` with its host key
(a daemon without one follows nothing), the CI its own release shelf. Once
a minute it asks for the channel's newest build, a CI build number. A build
newer than its own (the CI pipeline number the build job stamped into the
binary with `zh release stamp`; 0 for a build made anywhere else, so a
`cargo install` is replaced by the first published one) is fetched into
`<state-dir>/updates/<build>/`, its
`manifest.json` checked against `manifest.sig` with the keys compiled in
(`TRUSTED_KEYS`, `zeughaus-update/src/manifest.rs`), then the archive for the
host's platform against the size and SHA-256 the manifest gives, and
unpacked with `tar` (Windows 10's `tar.exe` reads the `.zip`). The new
binary must then answer `<binary> version` with exactly `<version> build
<n>` within 30 s, else the attempt fails (`the new <binary> does not start:
...`) and nothing is replaced. Only then it replaces itself by a rename,
keeping the replaced file as `<binary>.previous`, and the daemon also `zh`
beside it. The CI replaces `zeughaus-ci` only and restarts by
`exec` of its own path with the same arguments. The daemon
restarts the way its own `SIGUSR1` does and then has each worker of the old
build restart into the new one. On Windows the service ends for the
restart, and its failure actions start the new binary 5 s later. A failed
attempt is logged as `[update] build <n>: <error>`; a build that failed its
checks or its install is not tried again by that process, one whose files
did not arrive is fetched again at the next look.

The editor updates itself, apart from the daemon: a stamped editor follows
the `channel` of its `editor.toml` (`dev` by default) at the first `ci` of
`zeughaus.toml`, fetches a newer build in the background over `/releases`,
checks it like a daemon's update and stages it under
`~/.local/share/zeughaus/app/<build>/` (`%LOCALAPPDATA%\zeughaus\app` on
Windows; on macOS the app bundle replaces itself). The notice "Build N is
ready" restarts into it, and every later start hands over to the staged
build (on trial like a daemon's: three starts that do not stay up 120 s go
back to the installed editor). `zeughaus version` prints `<version> build
<n>`; a `cargo run` editor (build 0) never updates.

A new build is on trial. `<state-dir>/updates/state.json` records
`installed`, `previous`, `starts`, `confirmed`, `refreshed` and `refused`.
Each start of an installed, unconfirmed build counts; after 120 s of running
it is confirmed (`[update] build <n> confirmed`). The 4th start of an
unconfirmed build puts the `.previous` files back, refuses that build until a
newer one is published, logs `[update] build <n> did not come up 3 times; back
to build <m>` and `exec`s the old binary (Windows: the process ends, and the
service's failure actions start it again). `zeughausd [--state-dir D]
update status|rollback` and `zeughaus-ci [--state-dir D] update
status|rollback` read and undo that:
`status` prints `following <channel>` (or `not following a channel
(no update.toml)`), `running build <own> (<version>)`, `installed <n>,
previous <m>, confirmed|unconfirmed, <k> starts` and `refused <n|->`;
`rollback` restores `.previous`, records it the same way and does not
restart, answering `rolled back to build <m>; restart the service to run it:
<hint>` with the hint of the host's profile from `install.toml`. The first
start of each newly installed build on a host with `install.toml` also
rewrites that profile's files (units, desktop entry, icon, VM scripts,
`maintain.toml`) from `<state-dir>/updates/<build>/staging/`, which the
updater keeps for the installed and the previous build; a changed unit gets
`daemon-reload` and applies at the next start of the service, and binaries
and service are not touched. tuco-pc, atik, sadala (daemon and CI) and
wohnzimmer all have `channel = "dev"`.

`zh release keygen <file>|bundle|stamp <build> <file>...|verify <dir>`
makes the signing key (seed in a 0600 file, public half printed for
`TRUSTED_KEYS`), bundles the platform archives into a signed release
directory (`manifest.json`, `manifest.sig`, `SHA256SUMS`; the seed comes
from `ZEUGHAUS_UPDATE_KEY`, never from an argument), writes a build number
into finished binaries and checks a release directory.

This repository is one of its repos: a push to `main`, a `v*` tag and the
CI's nightly round (`[nightly] at = "03:00"` in its `ci.toml`) run a build
job and a check job per platform, against the weida release the root
`Cargo.toml` pins, and post `zeughaus/<job>`
on the commit; pushes to other branches start nothing. `build-<platform>`
packs `zeughaus-<version>-<platform>.tar.gz` (`.zip` on Windows) into its
output, and `check-<platform>` runs clippy and the tests after it in the
same warm workspace (the unit tier on a push, both tiers on the nightly
and a tag; `check-linux-amd64` also runs `fmt`): `linux-amd64` (tuco-pc,
in the `.zeughaus-ci/trixie.Containerfile` image), `linux-arm64` (atik, the same
image in an Apple `container`), `windows-amd64` (the `wohnzimmer` runner's
host), `darwin-arm64` (atik's host; the editor as `Zeughaus.app` through
`deploy/macos-app.sh`). The `nightly` channel has `daily_cleanup`: the
nightly round's pipeline starts from empty workspaces, while a nightly queued
by hand, a rerun and a tag build warm. `.zeughaus-ci/build.sh` (and
`windows.ps1` on Windows) is their shared helper. `publish.sh` runs on
sadala after all eight,
bundles and signs them (the `zh` of the `linux-arm64` archive is
the tool) and leaves the bundle as its output, which the CI keeps as the
channel's release (`publish = true`; the two newest builds of a channel
stay) and serves over `/releases` and its HTTPS listener
(`https://10.8.0.1:7445/releases/zeughaus/<channel>/{latest,<build>/<file>}`,
the CI's key pinned). The channel
follows the event: a push to `main` is `dev`, the nightly `nightly`, a tag
`release`; the last two also become a GitHub release (`nightly-<date>` as a
prerelease, the seven newest kept; a tag `v<version>` with the CHANGELOG
section as its body, and it must equal the workspace version). Two secrets
in OpenBao `secret/zeughaus/git.doodleshnookie.net/tuco86/zeughaus/shell` back it, granted to `push main`, `nightly`
and `tag v*`: `ZEUGHAUS_UPDATE_KEY` (the signing seed) and
`ZEUGHAUS_GITHUB_TOKEN` (contents write on `tuco86/zeughaus`).
Forgejo reaches the CI as the bot user `zeughaus`
(write on zeughaus, read on weida); its tokens and the webhook secret are
in OpenBao under `secret/zeughaus/zeughaus`. A change to `.zeughaus-ci/` is checked with
`zeughaus-ci check` before it is pushed. `DESIGN.md` section 14 describes how it
works.

### Agent stack and reload

An agent never drives the user's desktop. It builds its own binaries with
the `remote` feature into a separate target directory (so it neither
replaces the user's binaries nor holds their build lock), runs them against
its own state directory, and drives a headless editor over a
control socket:

```
CARGO_TARGET_DIR=target/agent cargo build -p zeughaus --features remote -p zeughausd -p zeughaus-cli -p zeughaus-ci
ZEUGHAUS_STATE_DIR=/tmp/zh-agent target/agent/debug/zeughausd serve
ZEUGHAUS_STATE_DIR=/tmp/zh-agent target/agent/debug/zeughaus --headless --control /tmp/zh-agent.sock
target/agent/debug/zeughaus ctl /tmp/zh-agent.sock key ctrl+space
target/agent/debug/zeughaus ctl /tmp/zh-agent.sock screenshot /tmp/shot.png
```

The daemon serves the agent's own user, keeps its state in
`/tmp/zh-agent/zeughausd/`, and starts its worker on `/tmp/zh-agent` and
the shims from `target/agent/debug/zeughausd`. The editor and
`zh` take `/var/lib/zeughausd/local.json` (on Windows
`%ProgramData%\zeughausd\local.json`) as this machine's
daemon before `$ZEUGHAUS_STATE_DIR/zeughausd/local.json`: on a host with a
root daemon an agent's editor reaches the user's own workspace there, not
the agent's daemon, so there an agent works in the simulation (below).

The control commands are `size`, `move X Y [MS]`, `down`, `up`,
`click X Y [BUTTON] [MODS]`, `dblclick`, `drag X1 Y1 X2 Y2 [STEPS] [MS]`,
`scroll X Y DY [DX]`, `key`,
`type`, `find`, `screenshot`, `record PATH`, `record-stop`, `resize`,
`scale`, `clip`, `clip-set`, `wait-idle`, `restart`, `quit` (coordinates in
logical pixels; `MS` paces a move or drag). `ctl` resolves a relative
`screenshot`/`record` path against its own working directory. `record`
writes an MP4 through `ffmpeg` with the pointer drawn in, for attaching to
an issue or PR by hand; screenshots and videos are never committed.
Signals to the agent's processes go by PID, never by name; an agent signals
only its own.

To test CI, the agent runs its own `zeughaus-ci --state-dir /tmp/zh-ci serve
--listen 127.0.0.1:7999` with a `ci.toml` that pins its agent daemon as a
host (`[hosts.<alias>] fingerprint`, from the daemon's `local.json`) and
names a runner of it (`[runners.<name>]` with that `host` and the agent's
`user`), copies the editor's `client.pem` into the CI's `clients/`, adds
`[[ci]]` with the CI's `endpoint` URL and the agent's user to the agent
daemon's `zeughausd.toml`, gives the worker an `enlist.toml` (`ci` = the
same URL), and lists the CI as `ci = [..]` in the headless editor's
`zeughaus.toml`. Never against the production CI or its Forgejo webhook.

When a change is finished, its gate passed and it is committed, the agent
integrates it into the user's running stack by pushing to `main`: the CI
builds and publishes it to `dev`, and every host installs it within a minute
of the publish. After `ci_wait` shows the dev pipeline succeeded, the agent
confirms with `zeughausd update status` on the host it can reach:
`installed <pipeline number>` at once and `confirmed` after 2 minutes; an
unconfirmed build that restarts three times is rolled back by the updater
itself. The agent does not install binaries or signal the user's processes,
and its own processes run from `target/agent`.

### Simulation

`sim/` runs the whole stack on podman machines from this checkout. `sim/up.sh`
builds `zeughaus` (with `remote`), `zeughausd`, `zh` and
`zeughaus-ci` in the `.zeughaus-ci/trixie.Containerfile` toolchain image
(`CARGO_TARGET_DIR` defaults to `target/sim`), and starts the machines: `ci`
(`10.77.0.2:7450`) on the wan; `home-gw` and `work-gw`, which masquerade
their LANs (`work-gw` refuses connections from the wan); `home-a`
(`10.77.1.10`, systemd, `install system`, users `hannes` and `zeughaus`,
`listen` 7460); `home-b`
(`10.77.1.11`, a root daemon without systemd); `work-a` (`10.77.2.10`, a
daemon of the user `runner` without `listen`, reached through the CI); and
`desk` (`10.77.1.20`, a headless editor on `/tmp/zh.sock` and
`zh`). The runners are `home-a-zeughaus` (the default),
`home-a-hannes` (sessions) and `work-a-runner` (`site=work`); sessions run
a fake omp (`ZEUGHAUS_OMP`). `sim/run.sh <scenario>|all` runs
`sim/scenarios/<name>.sh` (`topology`, `shell`, `nat`, `users`, `job`,
`live-transcript`, `session`, `editor`), each printing `PASS <name>`.
`sim/down.sh` removes the machines and their state (`ZH_SIM_STATE`, by
default `target/sim-state`) and keeps the images and the build. It needs
rootless podman that runs systemd containers (`--systemd=always`) and the
kernel's netkit devices; no pipeline runs it.

## Development Workflow

Plan, implement the minimal version, fix what you observe, refactor, commit,
push only after the gate:

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo nextest run -p <crate>` for each crate the change touches: the unit
  tier

The pipelines run the rest: a push runs the unit tier and the doctests on
every platform, the nightly and a release tag also the integration
tier (`--profile ci`). Integration tests are expensive: run only those the
change touches or the one that failed, by name (`cargo nextest run -p
<crate> --profile integration -E 'test(<name>)'`), and name the expected
duration first; never the whole suite, an unfiltered `--profile
integration` or `--profile ci`, or a nightly (`ci_run` nightly, `ci_rerun`
of a nightly) to check a change. The scheduled nightly confirms a fix. An
I/O test lives in a `mod io` inside its `#[cfg(test)] mod tests`;
`.config/nextest.toml` holds the tiers, each tier's expected time per test
(the `slow-timeout` period, reported as SLOW) and its ceiling at 12 periods
(`terminate-after = 12`), where nextest ends the test as TIMEOUT and prints
its output. A run past its budget is a finding to look at; a run that
reaches the ceiling is a hang.

`cargo publish --workspace --dry-run` belongs to the release (`RELEASING.md`
step 4), not to a change: it builds every crate again from its package and
took 7.6 min on 2026-10-18. A change that adds a crate or changes what a
crate includes checks that crate's file list with `cargo package -p <crate>
--no-verify --allow-dirty` (no compile).

Iterate with `cargo check -q --message-format short -p <crate>`. One cargo
invocation per workspace at a time; long runs get a generous timeout.

## Conventions

- Commits: `type(scope): summary`, one line, max 60 characters, imperative,
  why over what. Types: feat, fix, docs, chore, refactor, test, style, perf.
- No emojis in code, comments, docs or console output. All file content in
  English. Comments state constraints, invariants and reasons; never the
  history of how the code got here.
- Rust navigation and refactoring go through the language server
  (rust-analyzer): definitions, references, rename, diagnostics. Text search
  is for string literals, comments and non-Rust files.
- A node is configured through settings only: text in, the node parses and
  refuses with `ZeughausError::InvalidParameter`. No process matches on a
  node's type id to interpret its parameters.
- The editor never executes and does not depend on `zeughaus-runtime`; what
  it shows is what a worker reported.
- Worker and editor register the same plugin list in the same order; a
  native-only plugin is gated in the editor, not omitted from the worker.
- Anything that travels between processes has one definition: graph rows in
  `zeughaus-core::document`, runtime traffic, routing frames and the
  daemon's local API in `zeughaus-link`, the workspace in
  `zeughaus-workspace`, terminals in kraxn. Changing a wire type means
  changing both ends in one commit.
- The Rust toolchain is pinned in `rust-toolchain.toml`; bumping it also
  changes the `FROM` tag of `.zeughaus-ci/trixie.Containerfile`.

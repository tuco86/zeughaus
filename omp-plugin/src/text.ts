// The texts zeughaus-cli renders around the CI's answers, ported character for character so
// that the plugin's tools answer an agent what `zh` prints: the <zeughaus-ci> block and a pending
// onboarding request (zeughaus-cli/src/ci/repo.rs), the CI's state, pipelines, logs, timings,
// job state stores and a late job's report (tools.rs), tickets (docs.rs), a session's
// description and the claim lines (mod.rs), and the plan header readers (zeughaus-link/src/ci.rs).
// The shared cases in ../fixtures/ hold both sides to the same output. Pure.

import {
  type CiOverview,
  type ClaimSubject,
  type ClaimView,
  type DocLink,
  type DocView,
  type JobDefView,
  type JobTiming,
  type JobView,
  MAX_TIMING_ROWS,
  type MachineView,
  type PipelineView,
  type RepoView,
  type SessionView,
  type StateVersionView,
  type StateView,
  type TicketComment,
  type TicketSuggestion,
  type TransferView,
} from "./protocol.ts";

/** Runs of whitespace, newlines included, as single spaces. */
export function oneLine(text: string): string {
  return text
    .split(/\s+/)
    .filter((part) => part !== "")
    .join(" ");
}

/** The first seven characters of a commit id, `-` when there is none. */
export function short(sha: string | null | undefined): string {
  return sha ? sha.slice(0, 7) : "-";
}

/** Rust's `str::lines`: split at `\n`, a `\r` before it dropped, no empty last line. */
function lines(text: string): string[] {
  const parts = text.split("\n");
  const last = parts.pop() as string;
  const out = parts.map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
  if (last !== "") out.push(last);
  return out;
}

/** `items` joined by commas, or `none`. */
function listed(items: string[]): string {
  return items.length === 0 ? "none" : items.join(", ");
}

/** `text` padded with spaces to `width` characters, as Rust's `{:<width}` counts them. */
function padEnd(text: string, width: number): string {
  return text + " ".repeat(Math.max(0, width - [...text].length));
}

/**
 * `x` with one decimal as Rust's `{:.1}` writes it: the exact value rounded, a tie to the even
 * digit. `toFixed` rounds a tie up; of the ties a double holds (k.25 and k.75) only k.25 differs.
 */
function fixed1(x: number): string {
  return Number.isInteger(x * 4) && (x * 4) % 4 === 1 ? `${Math.floor(x)}.2` : x.toFixed(1);
}

/** `a - b`, 0 when `b` is the later one. */
const since = (a: number, b: number): number => Math.max(0, a - b);

/** The repository as an agent is told of it, one fact per line and without a final newline. */
export function describe(view: RepoView, head: string | null): string {
  const out = [
    `${view.name} (${view.forge}): ${view.default_branch} ${oneLine(view.branch)}`,
    headLine(view, head),
    `channels: ${listed(
      view.channels.map((channel) =>
        channel.responsible
          ? `${channel.channel} #${channel.latest} ${channel.status} (responsible: ${holderText(channel.responsible)})`
          : `${channel.channel} #${channel.latest} ${channel.status}`,
      ),
    )}`,
    ...jobLines(view),
    runnersLine(view),
    `platforms: ${listed(view.platforms.map(([platform, target]) => `${platform} -> ${target}`))}`,
    ...docLines(view),
  ];
  const setup = view.setup ?? [];
  if (setup.length > 0) out.push("setup:", ...setup.map((line) => `  ${oneLine(line)}`));
  return out.join("\n");
}

/** The open tickets and the tickets that are planned, wait or run, each line left out when it has none. */
function docLines(view: RepoView): string[] {
  const tickets = (view.docs ?? []).filter((doc) => doc.kind === "ticket");
  const open = tickets
    .filter((doc) => doc.state === "open")
    .map((doc) => `#${doc.number} ${doc.title} (from ${doc.source})`);
  const active = tickets
    .filter((doc) => !["open", "done", "dismissed", "merged"].includes(doc.state))
    .map((doc) => `#${doc.number} ${doc.state} ${doc.title}`);
  const out: string[] = [];
  if (open.length > 0) out.push(`Open tickets: ${open.join(", ")}`);
  if (active.length > 0) out.push(`Tickets: ${active.join(", ")}`);
  return out;
}

/** The newest pipeline of the checkout's commit, with why it failed or never ran its jobs. */
function headLine(view: RepoView, head: string | null): string {
  if (head === null) return "HEAD: no commit";
  const sha = short(head);
  const pipeline = view.head;
  if (!pipeline) return `HEAD ${sha}: no pipeline (not pushed, or no job selected)`;
  let line = `HEAD ${sha}: ${pipeline.channel} #${pipeline.number} ${pipeline.status}`;
  if (pipeline.status === "failed") {
    const job = pipeline.jobs.find((j) => j.status === "failed");
    if (job) {
      line += `: ${job.name} failed`;
      const cause = oneLine(job.cause ?? "");
      if (cause !== "") line += `: ${cause}`;
    }
  } else if (pipeline.status !== "running" && pipeline.status !== "succeeded") {
    const note = oneLine(pipeline.note);
    if (note !== "") line += `: ${note}`;
  }
  return line;
}

/** The jobs block, or the one line that says why there is none. Columns count code points. */
function jobLines(view: RepoView): string[] {
  if (view.jobs.length === 0) return [`jobs: ${oneLine(view.jobs_note) || "none"}`];
  const out = [
    view.jobs_sha === null
      ? "jobs (run_jobs takes these names):"
      : `jobs at ${short(view.jobs_sha)} (run_jobs takes these names):`,
  ];
  const places = view.jobs.map(placeOf);
  const nameWidth = Math.max(0, ...view.jobs.map((job) => [...job.name].length));
  // A job that cannot be placed has a sentence for a place, which must not push the others'
  // notes out of line.
  const placeWidth = Math.max(
    0,
    ...view.jobs.flatMap((job, i) => (job.placement === "" ? [[...(places[i] as string)].length] : [])),
  );
  view.jobs.forEach((job, i) => {
    const place = places[i] as string;
    out.push(`  ${padEnd(job.name, nameWidth)}  ${padEnd(place, placeWidth)}  ${notesOf(job)}`.trimEnd());
  });
  return out;
}

/** `<runner> <at>`, or why the job has no runner. */
function placeOf(job: JobDefView): string {
  return job.placement === "" ? `${job.runner} ${job.at}` : `cannot be placed: ${oneLine(job.placement)}`;
}

/** What starts the job, its stores, its secrets and what keeps `run_jobs` from it, by semicolons. */
function notesOf(job: JobDefView): string {
  const parts: string[] = [];
  if (job.on.length > 0) parts.push(`on ${job.on.join(", ")}`);
  if (job.needs.length > 0) parts.push(`needs ${job.needs.join(", ")}`);
  if (job.channels.length > 0) parts.push(`channels ${job.channels.join(", ")}`);
  const state = job.state ?? [];
  if (state.length > 0) parts.push(`state ${state.join(", ")}`);
  if (job.secrets.length > 0) parts.push(`secrets ${job.secrets.join(", ")} (none in run_jobs)`);
  // An unplaced job already says it has no place.
  if (!job.manual && job.placement === "") {
    parts.push(job.at.startsWith("machine:") ? "run_jobs cannot run it (Windows VM)" : "run_jobs cannot run it");
  }
  return parts.join("; ");
}

/** The runners and their state, then the machines (Windows VMs) when there are any. */
function runnersLine(view: RepoView): string {
  const named = (vm: boolean): string[] =>
    view.machines
      .filter((machine) => (machine.kind === "windows-vm") === vm)
      .map((machine) => `${machine.name} ${machine.status}`);
  const machines = named(true);
  const line = `runners: ${listed(named(false))}`;
  return machines.length > 0 ? `${line}; machines: ${machines.join(", ")}` : line;
}

/** What an agent is told of an origin the CI does not build yet but has an onboarding request for. */
export function pendingText(origin: string, doc: DocView): string {
  let text = `${origin} is not in the CI's ci.toml yet: onboarding request #${doc.number} for ${doc.repo} is ${doc.state}`;
  if (doc.state === "approved") text += "; the CI is onboarding it";
  const note = doc.note ?? "";
  if (note !== "") text += `\nlast attempt failed: ${oneLine(note)}`;
  return text;
}

/** `5 s`, `3 min`, `2 h`: seconds below two minutes, minutes below two hours, else hours. */
function age(seconds: number): string {
  if (seconds < 120) return `${seconds} s`;
  if (seconds < 7200) return `${Math.floor(seconds / 60)} min`;
  return `${Math.floor(seconds / 3600)} h`;
}

/** `ci_status`: the CI at a glance, led by the CI's own build when it has one. */
export function statusText(overview: CiOverview, now: number): string {
  let text = (overview.build ?? 0) > 0 ? `ci build ${overview.build}\n` : "";
  text += section(
    "channels",
    overview.channels.map((c) => {
      const line = `${c.repo}/${c.channel} #${c.latest} ${c.status}`;
      return c.load == null ? line : `${line}: ${c.load}`;
    }),
  );
  text += section(
    "machines",
    overview.machines.map((m) => {
      let line = `${m.name} ${m.kind} ${m.status}`;
      if ((m.build ?? 0) > 0) line += ` build ${m.build}`;
      if (m.jobs.length > 0) line += ` [${m.jobs.map((job) => `${job.repo}#${job.number}/${job.job}`).join(", ")}]`;
      return line;
    }),
  );
  text += section(
    "queued",
    (overview.queued ?? []).map(
      (q) =>
        `${q.repo}/${q.channel} ${q.event} ${q.git_ref} ${short(q.sha)} (${q.actor}) ${age(since(now, q.received))} ago`,
    ),
  );
  text += section(
    "platforms",
    (overview.platforms ?? []).map(([platform, target]) => `${platform} -> ${target}`),
  );
  // Only while a request waits or runs: most of the time there is none.
  const onboarding = (overview.repos ?? []).flatMap((r) =>
    r.onboarding == null
      ? []
      : [`${r.repo} #${r.onboarding} ${r.origin}: ${r.awaiting > 0 ? "awaiting approval" : "onboarding"}`],
  );
  if (onboarding.length > 0) text += section("onboarding", onboarding);
  return text;
}

/** `title`, then each line indented, or `none`. */
function section(title: string, items: string[]): string {
  return `${title}\n${items.length === 0 ? "  none\n" : items.map((line) => `  ${line}\n`).join("")}`;
}

/** `#<n> <status> <event> <ref> <sha7> <subject> (<actor>)` */
function pipelineLine(pipeline: PipelineView): string {
  let line = `#${pipeline.number} ${pipeline.status} ${pipeline.event} ${pipeline.git_ref} ${short(pipeline.sha)}`;
  const subject = oneLine(pipeline.subject ?? "");
  if (subject !== "") line += ` ${subject}`;
  const actor = pipeline.actor ?? "";
  if (actor !== "") line += ` (${actor})`;
  return line;
}

/** `<repo>/<channel>` and the pipeline's line: how every text about one pipeline begins. */
export function pipelineHeader(pipeline: PipelineView): string {
  return `${pipeline.repo}/${pipeline.channel} ${pipelineLine(pipeline)}`;
}

/** `ci_pipelines`: one line per pipeline, newest first; without a channel each line starts with it. */
export function pipelinesText(repo: string, channel: string, pipelines: PipelineView[]): string {
  if (pipelines.length === 0) return channel === "" ? `no pipelines in ${repo}` : `no pipelines in ${repo}/${channel}`;
  return pipelines
    .map((pipeline) => (channel === "" ? `${pipeline.channel} ${pipelineLine(pipeline)}\n` : `${pipelineLine(pipeline)}\n`))
    .join("");
}

/** `ci_pipeline`: the header, then every job; a failed job adds why. */
export function pipelineText(pipeline: PipelineView): string {
  let text = `${pipelineHeader(pipeline)}\n`;
  if (pipeline.note !== "") text += `note: ${oneLine(pipeline.note)}\n`;
  const load = pipelineLoad(pipeline);
  if (load !== undefined) text += `load: ${load}\n`;
  for (const job of pipeline.jobs) {
    text += `${jobLine(job)}\n`;
    const shared = job.shared_with ?? [];
    if (shared.length > 0) text += `    shared with: ${shared.join(", ")}\n`;
    if (job.cause != null) text += `    cause: ${oneLine(job.cause)}\n`;
    if (job.excerpt != null) {
      text += "    excerpt:\n";
      for (const line of lines(job.excerpt)) text += `      ${line}\n`;
    }
  }
  return text;
}

/** `  <name> <status> <place> <note> (<load>)` */
function jobLine(job: JobView): string {
  const parts = [job.name, job.status, job.place, oneLine(job.note)].filter((part) => part !== "");
  const load = loadText(job);
  return load === undefined ? `  ${parts.join(" ")}` : `  ${parts.join(" ")} (${load})`;
}

/** Run time over the expected time in tenths, rounded half up: 34 is 3.4x. */
function factorTenths(job: JobView): number | undefined {
  const expected = job.expected_secs ?? 0;
  if (expected <= 0 || job.started == null || job.finished == null) return undefined;
  return Math.floor((since(job.finished, job.started) * 10 + Math.floor(expected / 2)) / expected);
}

/**
 * `3.4x expected` when the factor is known, then whom the job shared its runner with when that
 * is known; nothing before the job has both started and finished.
 */
function loadText(job: JobView): string | undefined {
  if (job.started == null || job.finished == null) return undefined;
  const parts: string[] = [];
  const tenths = factorTenths(job);
  if (tenths !== undefined) parts.push(`${Math.floor(tenths / 10)}.${tenths % 10}x expected`);
  const shared = job.shared_with;
  if (shared != null) {
    if (shared.length === 0) parts.push("runner not shared");
    else if (shared.length === 1) parts.push("shared its runner with 1 other job");
    else parts.push(`shared its runner with ${shared.length} other jobs`);
  }
  return parts.length === 0 ? undefined : parts.join(", ");
}

/**
 * `<job> <load>` of the job a finished pipeline is judged by: its first failed job with a load,
 * else the one with the highest factor (the first of equals), else the first with a load.
 */
function pipelineLoad(view: PipelineView): string | undefined {
  if (view.finished == null) return undefined;
  const loaded = view.jobs.flatMap((job) => {
    const text = loadText(job);
    return text === undefined ? [] : [{ job, text }];
  });
  let slowest: { factor: number; entry: (typeof loaded)[number] } | undefined;
  for (const entry of loaded) {
    const factor = factorTenths(entry.job);
    if (factor !== undefined && (slowest === undefined || factor > slowest.factor)) slowest = { factor, entry };
  }
  const judged = loaded.find(({ job }) => job.status === "failed") ?? slowest?.entry ?? loaded[0];
  return judged && `${judged.job.name} ${judged.text}`;
}

/** `ci_log`: the lines, and a note when the job may still add to them. */
export function logText(text: string, finished: boolean): string {
  const out = `${text.replace(/\n+$/, "")}\n`;
  return finished ? out : `${out}(the job still runs; more output may follow)\n`;
}

/**
 * `ci_timing` without a job: when the pipeline was created and how long it took, then for every
 * job when it was assigned, started and ended (seconds after the pipeline's creation), how long
 * it staged and ran, and under it the inputs that moved to its runner.
 */
export function timingText(pipeline: PipelineView): string {
  const created = pipeline.created;
  const day = created % 86_400;
  const two = (n: number): string => String(n).padStart(2, "0");
  let text = `${pipelineHeader(pipeline)}\ncreated ${two(Math.floor(day / 3600))}:${two(Math.floor((day % 3600) / 60))}:${two(day % 60)} UTC, `;
  text += pipeline.finished == null ? "running\n" : `took ${since(pipeline.finished, created)} s\n`;
  const offset = (at: number | null | undefined): string => (at == null ? "-" : `+${since(at, created)} s`);
  const between = (from: number | null | undefined, to: number | null | undefined): string =>
    from == null || to == null ? "-" : `${since(to, from)} s`;
  for (const job of pipeline.jobs) {
    text += `  ${padEnd(job.name, 20)} ${padEnd(job.status, 9)} assigned ${offset(job.assigned)} started ${offset(job.started)} ended ${offset(job.finished)} staging ${between(job.assigned, job.started)} ran ${between(job.started, job.finished)}\n`;
    for (const transfer of job.transfers ?? []) text += `${transferLine(transfer, job.assigned)}\n`;
  }
  return text;
}

/**
 * `    input <need>: <size> MB in <s> s`, then `, <m> MB moved` when fewer compressed bytes
 * crossed the wire than the set holds, and `(fetched early)` when the set was there before the
 * job was assigned; `failed: <error>` or `receiving` in place of all of it.
 */
function transferLine(transfer: TransferView, assigned: number | null | undefined): string {
  const mb = (bytes: number): string => `${fixed1(bytes / 1e6)} MB`;
  let what: string;
  if (transfer.error != null) {
    what = `failed: ${oneLine(transfer.error)}`;
  } else if (transfer.finished == null) {
    what = "receiving";
  } else {
    const size = transfer.bytes == null ? "-" : mb(transfer.bytes);
    const moved =
      transfer.moved != null && transfer.moved !== transfer.bytes ? `, ${mb(transfer.moved)} moved` : "";
    const early = assigned != null && transfer.finished <= assigned ? " (fetched early)" : "";
    what = `${size} in ${since(transfer.finished, transfer.started)} s${moved}${early}`;
  }
  return `    input ${transfer.need}: ${what}`;
}

/**
 * `ci_timing` with a job: how much output it has and how long it spans, then the lines that the
 * longest pauses follow, each with its number, when it began and how long it stood.
 */
export function jobTimingText(repo: string, number: number, job: string, timing: JobTiming): string {
  const seconds = (ms: number): string => fixed1(ms / 1000);
  let text = `${repo} #${number} ${job}: ${timing.lines} lines over ${seconds(timing.span_ms)} s of output`;
  text += timing.finished ? "\n" : ", still running\n";
  if (timing.truncated) text += `(only the last ${MAX_TIMING_ROWS} rows of output were read)\n`;
  if (timing.slowest.length > 0) {
    text += `the ${timing.slowest.length} lines followed by the longest pauses, in output order:\n`;
    const width = Math.max(...timing.slowest.map((line) => String(line.line ?? 0).length));
    for (const line of timing.slowest) {
      text += `  ${String(line.line ?? 0).padStart(width)}| +${seconds(line.at_ms)} s  ${seconds(line.took_ms)} s  ${line.text}\n`;
    }
  }
  return text;
}

/**
 * `ci_state`: one line per store of `repo` with its newest version, or with `name` one line per
 * version of that store; throws when there is no such store.
 */
export function statesText(repo: string, states: StateView[], name: string | undefined, now: number): string {
  const line = (store: string, v: StateVersionView): string =>
    `${store}  #${v.number} ${fixed1((v.bytes ?? 0) / 1e6)} MB ${v.files ?? 0} files, saved ${age(since(now, v.saved ?? 0))} ago`;
  if (name !== undefined) {
    const versions = states.find((state) => state.name === name && (state.versions ?? []).length > 0)?.versions;
    if (!versions) throw new Error(`no state ${name} in ${repo}`);
    return versions.map((v) => line(name, v)).join("\n");
  }
  const out = states.flatMap((state) => {
    const versions = state.versions ?? [];
    const newest = versions[0];
    return newest ? [`${line(state.name, newest)} (${versions.length} versions)`] : [];
  });
  return out.length === 0 ? `no state in ${repo}` : out.join("\n");
}

/** `responsible: <holder> (holds #m)\n` for pipeline `number`; empty when nobody holds it. */
export function responsibilityLine(number: number, claim: ClaimView | null): string {
  if (!claim) return "";
  const held = claim.subject.number;
  return held === number
    ? `responsible: ${holderText(claim)}\n`
    : `responsible: ${holderText(claim)} (holds #${held})\n`;
}

/** 4 to 40 hex digits: what the CI accepts as the start of a commit id. */
export function isShaPrefix(sha: string): boolean {
  return /^[0-9a-fA-F]{4,40}$/.test(sha);
}

/** A running job and how far it is into its expected time. */
export interface Lateness {
  job: string;
  place: string;
  elapsed: number;
  expected: number;
  /** The expected time came from the call, not from the CI's measure. */
  given: boolean;
}

/** The multiple of its expected time a job has reached. */
export function multiple(late: Lateness): number {
  return Math.floor(late.elapsed / late.expected);
}

/**
 * Every running job of `view` that has started (with `job`, only that one) whose expected time is
 * `given` (seconds, from the call) or else its own measure; jobs with neither, or 0, are left out.
 */
export function lateness(
  view: PipelineView,
  job: string | undefined,
  given: number | undefined,
  now: number,
): Lateness[] {
  return view.jobs.flatMap((j) => {
    if (j.status !== "running" || (job !== undefined && j.name !== job) || j.started == null) return [];
    const expected = given ?? j.expected_secs;
    if (expected == null || expected <= 0) return [];
    return [{ job: j.name, place: j.place, elapsed: since(now, j.started), expected, given: given !== undefined }];
  });
}

/** How far `job` of `view` is into its expected time at `now`; throws why there is no measure. */
export function lateJob(view: PipelineView, job: string, now: number): Lateness {
  const { repo, number } = view;
  const found = view.jobs.find((j) => j.name === job);
  if (!found) throw new Error(`no job ${job} in ${repo} #${number}`);
  if (found.status !== "running") throw new Error(`${job} of ${repo} #${number} is ${found.status}, not running`);
  const [late] = lateness(view, job, undefined, now);
  if (!late) throw new Error(`${job} of ${repo} #${number} has no expected time: no succeeded run at its place yet`);
  return late;
}

/** Those of `late` that reached a multiple of at least 1 above the one `baseline` holds for them. */
export function crossed(late: Lateness[], baseline: Map<string, number>): Lateness[] {
  return late.filter((l) => multiple(l) >= 1 && multiple(l) > (baseline.get(l.job) ?? 0));
}

/** What one late job does: how long it runs against its expected time, what else its machine runs, its last lines. */
export function lateBlock(
  view: PipelineView,
  late: Lateness,
  machines: MachineView[] | { error: string },
  log: string | { error: string },
): string {
  const { repo, number } = view;
  const source = late.given ? "given as expected_minutes" : "measured from its last successful runs";
  let text = `late: ${late.job} on ${late.place}: running ${late.elapsed} s, ${multiple(late)}x its expected ${late.expected} s (${source})\n`;
  const isThis = (j: { repo: string; number: number; job: string }): boolean =>
    j.repo === repo && j.number === number && j.job === late.job;
  if ("error" in machines) {
    text += `  machine: not known (${machines.error})\n`;
  } else {
    const machine = machines.find((m) => m.jobs.some(isThis));
    if (!machine) {
      text += "  machine: not known (the CI lists no machine for it)\n";
    } else {
      const others = machine.jobs.filter((j) => !isThis(j)).map((j) => `${j.repo}#${j.number}/${j.job}`);
      text +=
        others.length === 0
          ? `  ${machine.name}: runs no other job\n`
          : `  ${machine.name}: also runs ${others.join(", ")}\n`;
    }
  }
  if (typeof log !== "string") {
    text += `  last lines: not available (${log.error})\n`;
  } else {
    text += "  last lines:\n";
    for (const line of lines(log)) text += `    ${line.trimEnd()}\n`;
  }
  return text;
}

/** What the agent can do about a late job: wait on, or stop it. */
export function lateAdvice(view: PipelineView, job: string | undefined, givenMinutes: number | undefined): string {
  const { repo, number } = view;
  const jobArg = job === undefined ? "" : ` job=${job}`;
  const jobFlag = job === undefined ? "" : ` --job ${job}`;
  const minutes = givenMinutes === undefined ? "" : ` expected_minutes=${givenMinutes}`;
  return `the CI stops it only at its timeout_minutes; to wait on call ci_wait repo=${repo} number=${number}${jobArg}${minutes} (it answers again at the next multiple) or run \`zh pipeline wait ${number} --repo ${repo}${jobFlag}\` in the background; to stop it call ci_cancel repo=${repo} number=${number}\n`;
}

/**
 * The late report of one running job measured against the CI's expected time: how long it runs,
 * what else its machine runs, its last lines, and what the agent can do about it.
 */
export function lateReport(
  view: PipelineView,
  late: Lateness,
  machines: MachineView[] | { error: string },
  log: string | { error: string },
): string {
  return lateBlock(view, late, machines, log) + lateAdvice(view, undefined, undefined);
}

/** A `ci_wait` that stopped before what it waited for happened: the pipeline as it stands, and how to wait on. */
export function waitingText(pipeline: PipelineView, job: string | undefined, waitedSeconds: number): string {
  const { repo, number } = pipeline;
  const jobArg = job === undefined ? "" : ` job=${job}`;
  const jobFlag = job === undefined ? "" : ` --job ${job}`;
  return `${pipelineText(pipeline)}still running after ${waitedSeconds} s; call ci_wait again with repo=${repo} number=${number}${jobArg}\nto keep working meanwhile, run \`zh pipeline wait ${number} --repo ${repo}${jobFlag}\` as a background command; it answers once the pipeline has settled\n`;
}

/** `5m`, `3h`, `2d`: whole minutes below an hour, whole hours below a day, else whole days. */
function ticketAge(seconds: number): string {
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86_400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86_400)}d`;
}

/** A link's target as a ticket of `ownRepo` writes it: `#12` in its own repository, `#weida-12` in another. */
function reference(link: DocLink, ownRepo: string): string {
  return link.repo != null && link.repo !== ownRepo ? `#${link.repo}-${link.number}` : `#${link.number}`;
}

/** The comments of a ticket as a Markdown section, or nothing without any. */
function commentsText(comments: TicketComment[], now: number): string {
  if (comments.length === 0) return "";
  let text = "## Comments\n\n";
  for (const comment of comments) {
    text += `- ${comment.author}, ${ticketAge(since(now, comment.at))} ago:\n`;
    for (const line of lines(comment.text)) text += line === "" ? "\n" : `  ${line}\n`;
  }
  return text;
}

/** What a suggestion suggests: `keep it`, `merge it into #3`, ... */
function headline(suggestion: TicketSuggestion): string {
  switch (suggestion.verdict) {
    case "keep":
      return "keep it";
    case "dismiss":
      return "dismiss it";
    case "merge":
      return suggestion.into == null ? "merge it" : `merge it into #${suggestion.into}`;
    case "plan":
      return "plan it now";
    case "rewrite":
      return "rewrite it";
  }
}

/** `<headline> (<model>, <age> ago): <reason>`, and for a rewrite the new text after a blank line. */
function suggestionText(suggestion: TicketSuggestion, now: number): string {
  const text = `${headline(suggestion)} (${suggestion.model}, ${ticketAge(since(now, suggestion.created))} ago): ${suggestion.reason}\n`;
  const rewrite = suggestion.text ?? "";
  return rewrite === "" ? text : `${text}\n${rewrite}`;
}

/** `body` after its first non-empty line when that is its `# ` title, without the line breaks that follow. */
function textWithoutTitle(body: string): string {
  let at = 0;
  for (const raw of body.split(/(?<=\n)/)) {
    at += raw.length;
    const line = raw.replace(/\n$/, "").replace(/\r$/, "");
    if (line.trim() === "") continue;
    return line.startsWith("# ") ? body.slice(at).replace(/^[\n\r]+/, "") : body;
  }
  return body;
}

/** The text a reader is shown: the last failure of an onboarding request, the body, and what the request asks for. */
function shownText(doc: DocView): string {
  const note = doc.note ?? "";
  let text = note === "" ? "" : `> Last attempt failed: ${note}\n\n`;
  text += textWithoutTitle(doc.body ?? "");
  const spec = doc.onboard;
  if (spec) {
    const names = Object.keys(spec.grants).sort();
    const grants =
      names.length === 0 ? "none" : names.map((name) => `${name}: ${(spec.grants[name] ?? []).join(", ")}`).join("; ");
    text += `\n\n## Onboarding\n\n- repository: ${spec.url}\n- default branch: ${spec.default_branch}\n- grants: ${grants}`;
    if (spec.prerequisites.length > 0) {
      text += "\n- host prerequisites, confirmed by the owner:";
      for (const line of spec.prerequisites) text += `\n  - [ ] ${line}`;
    }
  }
  return text;
}

/** The tickets of the same repository that link to ticket `number`, in number order. */
function linkedFrom(number: number, docs: DocView[]): Array<[DocLink["kind"], number]> {
  return docs
    .flatMap((doc) =>
      (doc.links ?? [])
        .filter((link) => link.repo == null && link.number === number && doc.number !== number)
        .map((link): [DocLink["kind"], number] => [link.kind, doc.number]),
    )
    .sort((a, b) => a[1] - b[1]);
}

/** One ticket with its texts; `docs` (the repository's tickets) give the links that point at it. */
export function docText(doc: DocView, docs: DocView[], now: number): string {
  let text = `#${doc.number} ${doc.kind} ${doc.state}: ${doc.title}\nfrom ${doc.source}\ncreated ${ticketAge(since(now, doc.created))} ago\n`;
  const outgoing = (doc.links ?? []).map(
    (link) => `${link.kind === "depends_on" ? "depends on" : "related"} ${reference(link, doc.repo)}`,
  );
  const incoming = linkedFrom(doc.number, docs).map(([kind, n]) =>
    kind === "depends_on" ? `blocks #${n}` : `related #${n}`,
  );
  const links = [outgoing, incoming].filter((part) => part.length > 0).map((part) => part.join(", "));
  if (links.length > 0) text += `links: ${links.join("; ")}\n`;
  const filed = doc.filed ?? [];
  if (filed.length > 0) {
    const named = filed.map(
      (t) => `${t.repo === doc.repo ? `#${t.number}` : `#${t.repo}-${t.number}`} (${t.title})`,
    );
    text += `filed: ${named.join(", ")}\n`;
  }
  if (doc.suggestion) text += `suggestion: ${lines(suggestionText(doc.suggestion, now))[0] ?? ""}\n`;
  text += "\n";
  const parts = [shownText(doc).trimEnd(), commentsText(doc.comments ?? [], now).trimEnd()];
  const plan = doc.plan_text ?? "";
  if (plan !== "") parts.push(`## Plan (revision ${doc.revision ?? 0})\n\n${plan.trimEnd()}`);
  if (doc.report) {
    const from = doc.report.from_transcript ? "from the master's transcript, " : "";
    parts.push(`## Report (${from}${ticketAge(since(now, doc.report.written))} ago)\n\n${doc.report.text.trimEnd()}`);
  }
  const shown = parts.filter((part) => part !== "");
  if (shown.length > 0) text += `${shown.join("\n\n")}\n`;
  return text;
}

/** The groups a repository's documents are shown in, in this order, with their headings. */
const DOC_GROUPS = [
  ["review", "Awaiting review"],
  ["queue", "Queue"],
  ["in_progress", "In progress"],
  ["planning", "Planning"],
  ["open", "Open"],
  ["history", "History"],
] as const;
type DocGroup = (typeof DOC_GROUPS)[number][0];

function groupOf(doc: DocView): DocGroup {
  const ticket = doc.kind === "ticket";
  if ((ticket && doc.state === "review") || (!ticket && doc.state === "open")) return "review";
  if (ticket && doc.state === "approved") return "queue";
  if ((ticket && doc.state === "in_progress") || (!ticket && doc.state === "approved")) return "in_progress";
  if (ticket && (doc.state === "ready" || doc.state === "planning")) return "planning";
  if (ticket && doc.state === "open") return "open";
  return "history";
}

/**
 * `docs` in their groups, the empty ones left out: the queue in the order a master takes it,
 * planning in the order plan sessions take it, the history newest change first, the rest by number.
 */
function docGroups(docs: DocView[]): Array<[string, DocView[]]> {
  const order: Record<DocGroup, (a: DocView, b: DocView) => number> = {
    review: (a, b) => a.number - b.number,
    queue: (a, b) => (a.approved ?? 0) - (b.approved ?? 0) || a.number - b.number,
    in_progress: (a, b) => a.number - b.number,
    planning: (a, b) => (a.released ?? 0) - (b.released ?? 0) || a.number - b.number,
    open: (a, b) => a.number - b.number,
    history: (a, b) => b.changed - a.changed || b.number - a.number,
  };
  return DOC_GROUPS.flatMap(([group, title]): Array<[string, DocView[]]> => {
    const members = docs.filter((doc) => groupOf(doc) === group).sort(order[group]);
    return members.length === 0 ? [] : [[title, members]];
  });
}

/**
 * `docs`: one line per document under the heading of its group; a ticket that waits for its
 * dependencies says for which.
 */
export function docsText(docs: DocView[], now: number): string {
  let text = "";
  for (const [title, members] of docGroups(docs)) {
    text += `${title}:\n`;
    for (const doc of members) {
      const finished = doc.state === "done" || doc.state === "dismissed" || doc.state === "merged";
      const waits = doc.waits_for ?? [];
      const after =
        finished || waits.length === 0 ? "" : ` (after ${waits.map((link) => reference(link, doc.repo)).join(", ")})`;
      text += `  #${doc.number} ${doc.kind} ${doc.state}: ${doc.title} (${ticketAge(since(now, doc.changed))} ago)${after}\n`;
    }
  }
  return text;
}

/** The runners among the CI's machines, and the live sessions other than session `id`. */
export function sessionPeers(
  id: number,
  machines: MachineView[],
  sessions: SessionView[],
): [MachineView[], SessionView[]] {
  return [
    machines.filter((m) => m.kind === "runner"),
    sessions.filter((s) => s.id !== id && (s.state === "starting" || s.state === "running")),
  ];
}

/** What an agent session is told about itself and the runners around it. */
export function sessionText(session: SessionView, runners: MachineView[], others: SessionView[]): string {
  const doc = (s: SessionView): string => (s.doc != null ? ` #${s.doc}` : "");
  let text = `session ${session.id} ${session.kind} ${session.repo}${doc(session)} (${session.state})\n`;
  const host = runners.find((r) => r.name === session.runner);
  text += `runs on ${session.runner}: labels ${(host?.labels ?? []).join(",")}; addresses ${(host?.addresses ?? []).join(", ")}\n`;
  const machines = session.machines ?? [];
  if (machines.length > 0) {
    text += "machines:\n";
    for (const m of machines) text += `  ${m.name} ssh ${m.ssh ?? "-"} labels ${(m.labels ?? []).join(",")}\n`;
  }
  if (others.length > 0) {
    text += "other live sessions:\n";
    for (const o of others) text += `  #${o.id} ${o.kind} ${o.repo}${doc(o)} on ${o.runner}\n`;
  }
  text += "runners:\n";
  for (const r of runners) {
    text += `  ${r.name} ${r.status}${r.sessions ? " sessions" : ""} ${(r.labels ?? []).join(",")}\n`;
  }
  return text;
}

/** `ticket #3 of zeughaus`, `pipeline #12 of zeughaus`. */
export function subjectText(subject: ClaimSubject): string {
  return `${subject.on === "pipeline" ? "pipeline" : "ticket"} #${subject.number} of ${subject.repo}`;
}

/** `master zeughaus #38 on atik, terminal 7`, or `a session on atik, terminal 7` without a label. */
export function holderText(claim: ClaimView): string {
  return `${claim.label || "a session"} on ${claim.holder.runner}, terminal ${claim.holder.terminal}`;
}

/** What `zh claim take` says: the subject is ours now, or who holds it. */
export function claimText(subject: ClaimSubject, claim: ClaimView, ours: boolean): string {
  return ours ? `claimed ${subjectText(subject)}` : `${subjectText(subject)} is held by ${holderText(claim)}`;
}

/** Who is responsible for pipeline `number` of `repo`, as `zh pipeline responsible` says it. */
export function responsibleText(repo: string, number: number, claim: ClaimView | null): string {
  if (!claim) return `nobody holds ${repo} #${number} or an earlier failure of its jobs`;
  if (claim.subject.number === number) return `responsible for ${repo} #${number}: ${holderText(claim)}`;
  return `responsible for ${repo} #${number}: ${holderText(claim)} (holds #${claim.subject.number})`;
}

/** The longest title of one ticket, in UTF-8 bytes. */
const MAX_DOC_TITLE_BYTES = 200;
/** How many lines under its title a plan may carry its header lines in. */
const HEADER_LINES = 20;

/** The title of a plan: its first `# ` heading, cut to 200 bytes on a character boundary. */
export function planTitle(body: string): string {
  const heading = lines(body).find((line) => line.startsWith("# "));
  const title = heading?.slice(2).trim() ?? "";
  if (title === "") return "Untitled plan";
  const encoder = new TextEncoder();
  let bytes = 0;
  let cut = "";
  for (const char of title) {
    bytes += encoder.encode(char).length;
    if (bytes > MAX_DOC_TITLE_BYTES) break;
    cut += char;
  }
  return cut.trimEnd();
}

/** The tickets an `Includes: #3, #5` line among the plan's first lines names; throws a malformed one. */
export function includesNamed(body: string): number[] {
  const line = lines(body)
    .slice(0, HEADER_LINES)
    .find((l) => l.startsWith("Includes:"));
  if (line === undefined) return [];
  const malformed = new Error(`malformed Includes line: ${line}`);
  const list = line.slice("Includes:".length).trim();
  if (list === "") throw malformed;
  return list.split(",").map((item) => {
    const digits = item.trim();
    if (!/^#[0-9]+$/.test(digits) || BigInt(digits.slice(1)) > 0xffff_ffff_ffff_ffffn) throw malformed;
    return Number(digits.slice(1));
  });
}

/** The label selectors a `Runs on: os=linux; os=windows` line names, one per machine; throws a malformed one. */
export function runsOnNamed(body: string): string[] {
  const line = lines(body)
    .slice(0, HEADER_LINES)
    .find((l) => l.startsWith("Runs on:"));
  if (line === undefined) return [];
  const malformed = new Error(`malformed Runs on line: ${line}`);
  const list = line.slice("Runs on:".length).trim();
  if (list === "") throw malformed;
  const selectors = list.split(";").map((part) => part.trim());
  for (const selector of selectors) {
    if (selector === "" || !selector.split(",").every((term) => validLabel(term.trim()))) throw malformed;
  }
  return selectors;
}

/** Throws why `text` is no label selector: comma-separated `key` or `key=value` terms, or nothing. */
export function checkSelector(text: string): void {
  const trimmed = text.trim();
  if (trimmed === "") return;
  for (const term of trimmed.split(",").map((t) => t.trim())) {
    if (!validLabel(term)) throw new Error(`selector ${text}: ${JSON.stringify(term)} is not key or key=value`);
  }
}

/** A runner label: `key` or `key=value`, the key `[a-z0-9][a-z0-9-]*`, the value `[A-Za-z0-9._-]+`. */
export function validLabel(label: string): boolean {
  const at = label.indexOf("=");
  const key = at < 0 ? label : label.slice(0, at);
  return validName(key) && (at < 0 || /^[A-Za-z0-9._-]+$/.test(label.slice(at + 1)));
}

/** The shape of a runner, repository or job name: `[a-z0-9][a-z0-9-]*`. */
export function validName(name: string): boolean {
  return /^[a-z0-9][a-z0-9-]*$/.test(name);
}

/** Whether `value` is an omp session id rather than a session file. */
export function isSessionId(value: string): boolean {
  return /^[A-Za-z0-9_-]+$/.test(value);
}

// A repository's pipelines: list, read, log, timing, wait, rerun, cancel and queue them
// (zeughaus-cli/src/ci/tools.rs).

import { hostname } from "node:os";
import { expect, lastLines, machinesOrWhy } from "../calls.ts";
import {
  type CiRequest,
  MAX_LOG_CONTEXT,
  MAX_PIPELINES_PER_REQUEST,
  MAX_TIMING_LINES,
  type PipelineView,
  parseLineSpans,
} from "../protocol.ts";
import {
  type Lateness,
  crossed,
  isShaPrefix,
  jobTimingText,
  lateAdvice,
  lateBlock,
  lateness,
  logText,
  multiple,
  pipelineHeader,
  pipelineText,
  pipelinesText,
  timingText,
  waitingText,
} from "../text.ts";
import {
  type Calls,
  type ToolApi,
  claimPipeline,
  clamp,
  expectedMinutesParam,
  look,
  needed,
  nowSecs,
  pipelineParam,
  repoParam,
  responsibility,
  say,
  sleep,
  text,
  viewOf,
  waitFor,
  waitParam,
  whole,
} from "./common.ts";

/** Pipelines listed when the call gives no limit. */
const DEFAULT_PIPELINES = 10;
/** Lines of a job's output returned when the call gives no count. */
const DEFAULT_TAIL = 200;
/** The most lines of output one call returns; the CI cuts there too. */
const MAX_TAIL = 5000;
/** Lines `ci_timing` names when the call gives no count. */
const DEFAULT_TOP = 15;
/** The longest `expected_minutes` a call may give: a day. */
const MAX_EXPECTED_MINUTES = 1440;
/** Pause between two looks at a running pipeline. */
const POLL_MS = 2_000;
/**
 * How long a wait keeps looking at a CI that does not answer before it gives up on it: a restart
 * or a dropped link is over by then.
 */
const ERROR_GRACE_MS = 60_000;
/**
 * How long a rerun or a queued event is looked for in the pipeline list before the answer says it
 * has no number yet: the scheduler numbers an event within a tick unless a pipeline of the same
 * ref still runs.
 */
const NUMBERING_WAIT_MS = 30_000;

export function register(pi: ToolApi, calls: Calls): void {
  const z = pi.zod;

  pi.registerTool({
    name: "ci_pipelines",
    label: "CI pipelines",
    description:
      "A repository's pipelines, newest first, of one channel or all, one line each: #number status event ref sha subject (actor).",
    parameters: z.object({
      repo: repoParam(z),
      channel: z
        .string()
        .optional()
        .describe(
          "Channel name as ci_status lists it, for example dev, nightly or release; without it, every channel, each line starting with its channel.",
        ),
      limit: z
        .number()
        .int()
        .min(1)
        .optional()
        .describe(
          `How many pipelines to list, at most ${MAX_PIPELINES_PER_REQUEST}. Default: ${DEFAULT_PIPELINES}.`,
        ),
    }),
    approval: "read",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const limit = clamp(whole(params.limit) ?? DEFAULT_PIPELINES, 1, MAX_PIPELINES_PER_REQUEST);
      const channel = text(params.channel) ?? "";
      const request: CiRequest = { kind: "pipelines", repo, channel, before: null, limit };
      const { pipelines } = expect(await calls.ask(request, signal), "pipelines");
      return say(pipelinesText(repo, channel, pipelines));
    },
  });

  pi.registerTool({
    name: "ci_pipeline",
    label: "CI pipeline",
    description:
      "One pipeline: its header line, then every job with status, place and note. A failed job adds the line that says why it failed and the stored excerpt of its output.",
    parameters: z.object({ repo: repoParam(z), number: pipelineParam(z) }),
    approval: "read",
    loadMode: "essential",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const view = await viewOf(calls, repo, number, signal);
      return say(pipelineText(view) + (await responsibility(calls, repo, view.number, signal)));
    },
  });

  pi.registerTool({
    name: "ci_log",
    label: "CI log",
    description:
      "One job's output in a pipeline, live while the job runs: its last lines, the lines you name like read does, or the lines that match a pattern. Every line starts with its number; numbers count the lines that have text.",
    parameters: z.object({
      repo: repoParam(z),
      number: pipelineParam(z),
      job: z.string().describe("Job name as ci_pipeline lists it."),
      tail: z
        .number()
        .int()
        .min(1)
        .optional()
        .describe(`How many lines from the end, at most ${MAX_TAIL}. Default: ${DEFAULT_TAIL}.`),
      lines: z
        .string()
        .optional()
        .describe(
          "Lines to show instead of the last ones: 120-180, 120+40 (40 lines from 120), 120- (to the end), -60 (the last 60), comma-joined like 1-20,400-420. Not together with tail.",
        ),
      timestamps: z
        .boolean()
        .optional()
        .describe(
          "Prefix every line with the seconds since the job's first output; ci_timing names the slowest lines by number. Default: false.",
        ),
      pattern: z
        .string()
        .optional()
        .describe(
          "A regular expression (Rust regex syntax): only the lines that match it, searched over all of the job's stored output, or within `lines` when given. Not together with tail. For a failed test run: `panicked at|FAIL \\[|error(\\[|:)`.",
        ),
      context: z
        .number()
        .int()
        .min(0)
        .optional()
        .describe(`With pattern: lines before and after each match, at most ${MAX_LOG_CONTEXT}. Default: 0.`),
    }),
    approval: "read",
    loadMode: "essential",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const job = needed(text(params.job), "job");
      const tail = whole(params.tail);
      const named = text(params.lines);
      const pattern = text(params.pattern);
      const context = whole(params.context);
      if (named !== undefined && tail !== undefined) throw new Error("give tail or lines, not both");
      const lines = named === undefined ? [] : parseLineSpans(named);
      if (pattern !== undefined && tail !== undefined) {
        throw new Error("give pattern alone or with lines, not with tail");
      }
      if (context !== undefined && pattern === undefined) throw new Error("context goes with pattern");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const request: CiRequest = {
        kind: "log",
        repo,
        number,
        job,
        tail: clamp(tail ?? DEFAULT_TAIL, 1, MAX_TAIL),
        timestamps: params.timestamps === true,
        lines,
        pattern: pattern ?? null,
        context: context ?? 0,
      };
      const log = expect(await calls.ask(request, signal), "log");
      return say(logText(log.text, log.finished));
    },
  });

  pi.registerTool({
    name: "ci_timing",
    label: "CI timing",
    description:
      "Where a pipeline's time went. Without job: each job's assignment, start and end relative to the pipeline's creation, its staging time and the inputs it received. With job: the lines of that job's output that the longest pauses follow, with when each began and how long it stood. Each line comes with its number for ci_log's lines.",
    parameters: z.object({
      repo: repoParam(z),
      number: pipelineParam(z),
      job: z
        .string()
        .optional()
        .describe(
          "Job name as ci_pipeline lists it: tell where the time of its output went instead of the pipeline's.",
        ),
      top: z
        .number()
        .int()
        .min(1)
        .optional()
        .describe(`With job: how many lines to name, at most ${MAX_TIMING_LINES}. Default: ${DEFAULT_TOP}.`),
    }),
    approval: "read",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const job = text(params.job);
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      if (job === undefined) return say(timingText(await viewOf(calls, repo, number, signal)));
      const top = clamp(whole(params.top) ?? DEFAULT_TOP, 1, MAX_TIMING_LINES);
      const { timing } = expect(await calls.ask({ kind: "timing", repo, number, job, top }, signal), "timing");
      return say(jobTimingText(repo, number, job, timing));
    },
  });

  pi.registerTool({
    name: "ci_wait",
    label: "CI wait",
    description:
      "Wait until a pipeline, or one job of it, has settled, and answer with the pipeline as ci_pipeline does. Name the pipeline by number, or by the sha of its commit right after a push: a pipeline that does not exist yet is waited for. With neither, it waits for the pipeline of the working directory's HEAD. For a wait longer than a few minutes, run `zh pipeline wait <number> --repo <repo>` as a background command instead and keep working. When a running job reaches a multiple of its expected time it answers early, with the job's last lines and what else runs on its machine; the CI stops a job only at its timeout_minutes.",
    parameters: z.object({
      repo: repoParam(z),
      number: z.number().int().min(1).optional().describe("Pipeline number."),
      sha: z
        .string()
        .regex(/^[0-9a-fA-F]{4,40}$/, "4 to 40 hex digits")
        .optional()
        .describe(
          "The start of the commit id, instead of number: the newest pipeline of that commit in any channel.",
        ),
      job: z
        .string()
        .optional()
        .describe(
          "Wait for this job only; it has settled when it ended or was skipped because a job it needs failed.",
        ),
      wait_seconds: waitParam(z, "How long to wait for it to settle."),
      expected_minutes: expectedMinutesParam(z),
    }),
    approval: "read",
    loadMode: "essential",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const minutes = whole(params.expected_minutes);
      if (minutes !== undefined && !(minutes >= 1 && minutes <= MAX_EXPECTED_MINUTES)) {
        throw new Error(`expected_minutes must be 1 to ${MAX_EXPECTED_MINUTES}`);
      }
      const wanted = {
        repo: text(params.repo),
        number: whole(params.number),
        sha: text(params.sha),
        job: text(params.job),
        given: minutes === undefined ? undefined : minutes * 60,
        limitMs: waitFor(whole(params.wait_seconds)) * 1000,
      };
      return say(await wait(calls, ctx.cwd, wanted, signal));
    },
  });

  pi.registerTool({
    name: "ci_rerun",
    label: "CI rerun",
    description:
      "Queue the pipeline's event again, pinned to the commit it ran for. Answers with the new pipeline's number once the CI has numbered it. A manual run cannot be rerun: start a new one with run_jobs. A nightly is not rerun to check a fix: run the failed test by name instead.",
    parameters: z.object({ repo: repoParam(z), number: pipelineParam(z) }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const above = await newest(calls, repo, signal);
      expect(await calls.ask({ kind: "rerun", repo, number }, signal), "accepted");
      const actor = `rerun of #${number}`;
      const view = await numbered(calls, repo, above, (p) => p.actor === actor, signal);
      if (!view) {
        return say(
          `accepted: the rerun of #${number} has no number yet: it waits behind a running pipeline of the same ref; ci_pipelines lists it once it starts\n`,
        );
      }
      await claimPipeline(calls, repo, view.number, signal);
      return say(`accepted: #${view.number} reruns #${number}; ci_wait number=${view.number} waits for it\n`);
    },
  });

  pi.registerTool({
    name: "ci_cancel",
    label: "CI cancel",
    description:
      "Stop a running pipeline: its jobs are killed and the rest are skipped. Answers `accepted`.",
    parameters: z.object({ repo: repoParam(z), number: pipelineParam(z) }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      expect(await calls.ask({ kind: "cancel", repo, number }, signal), "accepted");
      return say("accepted");
    },
  });

  pi.registerTool({
    name: "ci_run",
    label: "CI run",
    description:
      "Queue a pipeline for the repository's default branch at its current head, as a push to it or the CI's nightly round would start it: the push pipeline again on the newest commit, or the nightly for the owner. A nightly runs every test tier and is no check of a change: run the tests the change touches or the test that failed by name instead. Tags (releases) are not queued here. Answers with the new pipeline's number once the CI has numbered it.",
    parameters: z.object({
      repo: repoParam(z),
      event: z
        .enum(["push", "nightly"])
        .describe(
          "push: as a push to the default branch; nightly: the repository's nightly, which the CI runs one after another with the other repositories' nightlies.",
        ),
    }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const event = needed(text(params.event), "event");
      if (event !== "push" && event !== "nightly") throw new Error("event is push or nightly");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const above = await newest(calls, repo, signal);
      const actor = manualActor();
      expect(await calls.ask({ kind: "queue", repo, nightly: event === "nightly", actor }, signal), "accepted");
      const view = await numbered(calls, repo, above, (p) => p.actor === actor && p.event === event, signal);
      if (!view) {
        return say(
          `accepted: the ${event} event has no number yet: it waits behind a running pipeline of the same ref or a running nightly, or no job's on selects it; ci_status lists the queue\n`,
        );
      }
      await claimPipeline(calls, repo, view.number, signal);
      return say(`accepted: ${pipelineHeader(view)}\nci_wait number=${view.number} waits for it\n`);
    },
  });
}

/** What `ci_wait` waits for: in `repo`, pipeline `number`, the newest of commit `sha`, or neither. */
interface WaitArgs {
  repo: string | undefined;
  number: number | undefined;
  sha: string | undefined;
  /** Wait for this job only. */
  job: string | undefined;
  /** The expected time of every job, in seconds, instead of the CI's measure. */
  given: number | undefined;
  limitMs: number;
}

/** A pipeline by its number, or the newest one of a commit until it shows up. */
type Wanted = { number: number } | { sha: string };

const describeWanted = (wanted: Wanted, repo: string): string =>
  "number" in wanted ? `${repo} #${wanted.number}` : `the one of ${wanted.sha} in ${repo}`;

/** Why a wait stopped: the CI could not be asked, and the pipeline goes on without it. */
const unreachable = (error: string, wanted: Wanted, repo: string): Error =>
  new Error(`${error} (the pipeline is ${describeWanted(wanted, repo)}; ci_wait asks again)`);

/**
 * Looks at a pipeline, named by its number or by the sha of its commit, until it has settled (or,
 * with `job`, that job has) or the limit has passed, and answers as `ci_pipeline` does. Named by
 * neither, it is the pipeline of the commit the checkout at `cwd` is at. A sha that matches no
 * pipeline yet is waited for: the push may not have reached the CI. Once it matches, the
 * pipeline is followed by its number, so a newer one of the same commit does not take its place.
 *
 * It answers early when a running job reaches a multiple of its expected time above the one it
 * was at on the first look: a job already past 1x when the call starts is reported at its next
 * multiple, so calling again right after a late answer waits for the next one.
 */
async function wait(calls: Calls, cwd: string, args: WaitArgs, signal?: AbortSignal): Promise<string> {
  const started = Date.now();
  if (args.number !== undefined && args.sha !== undefined) throw new Error("give either number or sha");
  if (args.sha !== undefined && !isShaPrefix(args.sha)) {
    throw new Error(`sha ${JSON.stringify(args.sha)} is not 4 to 40 hex digits`);
  }
  await calls.configured();
  let wanted: Wanted;
  if (args.number !== undefined) {
    wanted = { number: args.number };
  } else if (args.sha !== undefined) {
    wanted = { sha: args.sha };
  } else {
    const checkout = await calls.checkout(cwd);
    if (checkout.head === null) throw new Error(`${checkout.root} has no commit to wait for; give number or sha`);
    wanted = { sha: checkout.head };
  }
  const repo = await calls.repoOrCheckout(cwd, args.repo);
  const deadline = started + args.limitMs;
  let latest: PipelineView | undefined;
  // The multiple each running job was at on the first look.
  let baseline: Map<string, number> | undefined;
  let lastError: string | undefined;
  let failingSince: number | undefined;
  // The first look takes the pipeline for this terminal.
  let claimed = false;
  for (;;) {
    let looked: PipelineView | null | Error;
    try {
      looked =
        "number" in wanted
          ? await look(calls, repo, wanted.number, signal)
          : expect(await calls.ask({ kind: "find", repo, sha: wanted.sha }, signal), "pipeline").pipeline;
    } catch (e) {
      signal?.throwIfAborted();
      looked = e instanceof Error ? e : new Error(String(e));
    }
    if (looked instanceof Error) {
      // A CI that restarts or a link that drops is not the end of the wait: look again for a while.
      failingSince ??= Date.now();
      if (Date.now() - failingSince >= ERROR_GRACE_MS) throw unreachable(looked.message, wanted, repo);
      lastError = looked.message;
    } else if (looked === null) {
      if ("number" in wanted) throw new Error(`no pipeline ${repo} #${wanted.number}`);
      lastError = undefined;
      failingSince = undefined;
    } else {
      const view = looked;
      if (!claimed) {
        claimed = true;
        await claimPipeline(calls, repo, view.number, signal);
      }
      wanted = { number: view.number };
      lastError = undefined;
      failingSince = undefined;
      let settled = view.finished != null;
      if (args.job !== undefined) {
        const found = view.jobs.find((j) => j.name === args.job);
        if (!found) {
          const jobs = view.jobs.map((j) => j.name).join(", ");
          throw new Error(`no job ${args.job} in ${repo} #${view.number}; its jobs are ${jobs}`);
        }
        settled ||= found.status === "succeeded" || found.status === "failed" || found.status === "skipped";
      }
      if (settled) {
        const text = pipelineText(view);
        return view.status === "failed" ? text + (await responsibility(calls, repo, view.number, signal)) : text;
      }
      const late = lateness(view, args.job, args.given, nowSecs());
      if (baseline === undefined) {
        baseline = new Map(late.map((l) => [l.job, multiple(l)]));
      } else {
        const over = crossed(late, baseline);
        if (over.length > 0) return lateText(calls, view, over, args, signal);
      }
      latest = view;
    }
    const now = Date.now();
    if (now >= deadline) break;
    await sleep(Math.min(POLL_MS, deadline - now), signal);
  }
  const seconds = Math.floor((Date.now() - started) / 1000);
  if (latest) return waitingText(latest, args.job, seconds);
  if (lastError !== undefined) throw unreachable(lastError, wanted, repo);
  if ("sha" in wanted) {
    return `no pipeline of ${wanted.sha} in ${repo} after ${seconds} s; the push may not have reached the CI yet; call ci_wait again\n`;
  }
  throw new Error(`no pipeline ${repo} #${wanted.number}`);
}

/**
 * The answer of a wait that ends because jobs ran late: the pipeline, a block for each late job,
 * and what the agent can do. A failed question to the CI changes only its own line.
 */
async function lateText(
  calls: Calls,
  view: PipelineView,
  over: Lateness[],
  args: WaitArgs,
  signal?: AbortSignal,
): Promise<string> {
  const machines = await machinesOrWhy(calls, signal);
  let text = pipelineText(view);
  for (const late of over) {
    text += lateBlock(view, late, machines, await lastLines(calls, view.repo, view.number, late.job, signal));
  }
  return text + lateAdvice(view, args.job, args.given === undefined ? undefined : args.given / 60);
}

/** The number of `repo`'s newest pipeline of any channel, 0 without one. */
async function newest(calls: Calls, repo: string, signal?: AbortSignal): Promise<number> {
  const request: CiRequest = { kind: "pipelines", repo, channel: "", before: null, limit: 1 };
  return expect(await calls.ask(request, signal), "pipelines").pipelines[0]?.number ?? 0;
}

/**
 * The first pipeline of `repo` numbered above `above` that is `wanted`, looked for every poll
 * until the numbering wait is over; `undefined` then. An error of the CI ends the search at once.
 */
async function numbered(
  calls: Calls,
  repo: string,
  above: number,
  wanted: (view: PipelineView) => boolean,
  signal?: AbortSignal,
): Promise<PipelineView | undefined> {
  const deadline = Date.now() + NUMBERING_WAIT_MS;
  const request: CiRequest = { kind: "pipelines", repo, channel: "", before: null, limit: 10 };
  for (;;) {
    const { pipelines } = expect(await calls.ask(request, signal), "pipelines");
    const found = pipelines.filter((p) => p.number > above && wanted(p)).sort((a, b) => a.number - b.number)[0];
    if (found) return found;
    if (Date.now() + POLL_MS > deadline) return undefined;
    await sleep(POLL_MS, signal);
  }
}

/** `<user>@<host>`, with only the characters a name holds: who queued an event (zeughaus-link/src/manual.rs). */
function manualActor(): string {
  const env = process.env;
  const user = env.USER || env.USERNAME || env.LOGNAME || "unknown";
  const host = hostname().trim() || env.HOSTNAME?.trim() || env.COMPUTERNAME?.trim() || "unknown";
  return [...`${user}@${host}`].map((c) => (/^[A-Za-z0-9._@-]$/.test(c) ? c : "_")).join("");
}

// What the CI's tools share (zeughaus-cli/src/ci/tools.rs): what they ask, how they read their
// parameters, the parameters several of them take, and the questions several of them put.

import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { type Ci, expect } from "../calls.ts";
import type { Checkout } from "../checkout.ts";
import type { Pi, ToolResult, Zod, ZodType } from "../omp.ts";
import type { PipelineView } from "../protocol.ts";
import { claimHolder } from "../session-env.ts";
import { responsibilityLine } from "../text.ts";

/** What a tool asks: the CI, and the checkout it works in. */
export interface Calls extends Ci {
  /** The top level of the checkout `dir` is in. */
  toplevel(dir: string): Promise<string>;
  /** The checkout `dir` is in. */
  checkout(dir: string): Promise<Checkout>;
  /** `repo` when the call names one, else the CI's repository of the checkout at `cwd`. */
  repoOrCheckout(cwd: string, repo: string | undefined): Promise<string>;
}

/** The part of omp's API the tools use. */
export type ToolApi = Pick<Pi, "registerTool" | "exec" | "zod">;

/** How long a wait takes when the call does not say. */
const DEFAULT_WAIT_SECONDS = 540;
/** The longest wait a call may ask for. */
const MAX_WAIT_SECONDS = 600;

export function say(text: string): ToolResult {
  return { content: [{ type: "text", text }] };
}

export const nowSecs = (): number => Math.floor(Date.now() / 1000);

/** A string parameter; anything else is left out. */
export const text = (value: unknown): string | undefined => (typeof value === "string" ? value : undefined);
/** A number parameter; anything else is left out. */
export const whole = (value: unknown): number | undefined => (typeof value === "number" ? value : undefined);
/** A list of strings; anything else is none. */
export const texts = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];

/** A parameter the schema requires; omp checks it before a call, a direct caller may not. */
export function needed<T>(value: T | undefined, name: string): T {
  if (value === undefined) throw new Error(`invalid arguments: missing field \`${name}\``);
  return value;
}

export const clamp = (value: number, least: number, most: number): number => Math.min(Math.max(value, least), most);

/** How long a call may wait, in seconds: its `wait_seconds`, at most 600. */
export const waitFor = (seconds: number | undefined): number => Math.min(seconds ?? DEFAULT_WAIT_SECONDS, MAX_WAIT_SECONDS);

/** A call's `path` against the working directory `cwd`: as given when absolute, `~` the home directory. */
export function pathOf(cwd: string, path: string | undefined): string {
  if (path === undefined || path === "") return cwd;
  return resolve(cwd, path === "~" || path.startsWith("~/") ? join(homedir(), path.slice(1)) : path);
}

/** Resolves after `ms`, or rejects once `signal` ends the call. */
export function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  const { promise, resolve, reject } = Promise.withResolvers<void>();
  if (signal?.aborted) {
    reject(signal.reason);
    return promise;
  }
  const stop = (): void => {
    clearTimeout(timer);
    reject(signal?.reason);
  };
  const timer = setTimeout(() => {
    signal?.removeEventListener("abort", stop);
    resolve();
  }, ms);
  signal?.addEventListener("abort", stop, { once: true });
  return promise;
}

// The parameters several tools take. No maximum in a schema: omp refuses a call above one, while
// the tools clamp each limit and say so in the description, or refuse it with the range
// (`expected_minutes`). The defaults are the tools' own, named in the descriptions: a schema
// default is filled into the call, where an omitted `tail` must stay omitted.

export const repoParam = (z: Zod): ZodType =>
  z
    .string()
    .optional()
    .describe(
      "Repository name as ci_status lists it, for example zeughaus, default: the repository of the working directory's checkout.",
    );

export const pipelineParam = (z: Zod): ZodType => z.number().int().min(1).describe("Pipeline number.");

export const waitParam = (z: Zod, what: string): ZodType =>
  z
    .number()
    .int()
    .min(0)
    .optional()
    .describe(
      `${what} At most ${MAX_WAIT_SECONDS}; a larger value waits ${MAX_WAIT_SECONDS}. Default: ${DEFAULT_WAIT_SECONDS}.`,
    );

export const expectedMinutesParam = (z: Zod): ZodType =>
  z
    .number()
    .int()
    .min(1)
    .optional()
    .describe(
      "How long a job is expected to run, 1 to 1440. Default: the median of its last 5 successful runs at its place (at least 1 minute). The answer comes early when a running job reaches 1x, 2x, ... of it, so you can decide to wait on or ci_cancel; nothing is stopped by it.",
    );

/** Pipeline `number` of `repo` as the CI has it; `null` while it has no record. */
export async function look(calls: Calls, repo: string, number: number, signal?: AbortSignal): Promise<PipelineView | null> {
  return expect(await calls.ask({ kind: "pipeline", repo, number }, signal), "pipeline").pipeline;
}

/** Pipeline `number` of `repo`; throws when the CI has none. */
export async function viewOf(calls: Calls, repo: string, number: number, signal?: AbortSignal): Promise<PipelineView> {
  const view = await look(calls, repo, number, signal);
  if (!view) throw new Error(`no pipeline ${repo} #${number}`);
  return view;
}

/**
 * Takes pipeline `number` of `repo` for the zeughaus terminal omp runs in, if any. It only
 * informs, so nothing is said when it fails or someone else holds it.
 */
export async function claimPipeline(calls: Calls, repo: string, number: number, signal?: AbortSignal): Promise<void> {
  const holder = claimHolder();
  if (!holder) return;
  await calls.ask({ kind: "claim", subject: { on: "pipeline", repo, number }, holder }, signal).catch(() => undefined);
}

/** The `responsible:` line of pipeline `number` of `repo`; empty when nobody holds it or the CI cannot say. */
export async function responsibility(calls: Calls, repo: string, number: number, signal?: AbortSignal): Promise<string> {
  try {
    const { claim } = expect(await calls.ask({ kind: "responsible", repo, number }, signal), "responsible");
    return responsibilityLine(number, claim);
  } catch {
    return "";
  }
}

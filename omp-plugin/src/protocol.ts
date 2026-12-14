// The CI's `/ci` API as this plugin speaks it (zeughaus-link/src/ci.rs): the requests and replies
// it uses, their limits, which requests may be asked twice and how long each may take, and where
// the CI and this machine's client key are named (zeughaus-link/src/credentials.rs,
// zeughaus-cli/src/ci/client.rs). Pure: no fs, no process, no network.

import { posix, win32 } from "node:path";
import type { AskQuestion, AskReply } from "./ask.ts";

export const CI_PATH = "/ci";
/** The largest body of one ticket's proposal or plan, in bytes. */
export const MAX_DOC_BYTES = 256 << 10;
/** The largest request the CI reads. */
export const MAX_CI_REQUEST_BYTES = MAX_DOC_BYTES * 2 + (16 << 10);
/** The largest reply read from the CI. */
export const MAX_CI_REPLY_BYTES = 4 << 20;
/** Lines of a late job's output its report shows. */
export const LATE_TAIL = 10;
/** The most pipelines one `pipelines` request returns. */
export const MAX_PIPELINES_PER_REQUEST = 50;
/** The most lines one `timing` request names. */
export const MAX_TIMING_LINES = 100;
/** How many rows of a job's output, from its end, the CI reads for a log or a timing. */
export const MAX_TIMING_ROWS = 200_000;
/** The most spans one `log` request names. */
export const MAX_LOG_SPANS = 32;
/** The most lines of context a `log` search shows on either side of a match. */
export const MAX_LOG_CONTEXT = 20;
/** The most jobs one manual run names (zeughaus-link/src/manual.rs). */
export const MAX_MANUAL_JOBS = 16;
/** How long one question may take. */
export const CI_TIMEOUT_MS = 30_000;
/** How long a question that waits on the CI's model may take. */
export const MODEL_TIMEOUT_MS = 150_000;

// The views, snake_case as on the wire. A field the CI fills with a default when it reads an
// older record is optional here too.
export interface TransferView {
  need: string;
  started: number;
  finished: number | null;
  bytes: number | null;
  moved?: number | null;
  error: string | null;
}
export interface JobView {
  name: string;
  needs: string[];
  place: string;
  status: string;
  note: string;
  started: number | null;
  finished: number | null;
  code: number | null;
  cause?: string | null;
  excerpt?: string | null;
  assigned?: number | null;
  transfers?: TransferView[];
  expected_secs?: number | null;
  shared_with?: string[] | null;
}
export interface PipelineView {
  repo: string;
  number: number;
  channel: string;
  event: string;
  git_ref: string;
  sha: string | null;
  actor?: string;
  subject?: string;
  status: string;
  note: string;
  created: number;
  finished: number | null;
  jobs: JobView[];
}
export interface ClaimSubject {
  on: "ticket" | "pipeline";
  repo: string;
  number: number;
}
export interface ClaimHolder {
  runner: string;
  terminal: number;
  session?: number;
}
export interface ClaimView {
  subject: ClaimSubject;
  holder: ClaimHolder;
  label?: string;
  channel?: string;
  since: number;
  renewed: number;
}
export interface ChannelView {
  repo: string;
  channel: string;
  latest: number;
  status: string;
  load?: string | null;
  responsible?: ClaimView | null;
}
export interface JobDefView {
  name: string;
  file: string;
  on: string[];
  needs: string[];
  channels: string[];
  place: string;
  runner: string;
  at: string;
  placement: string;
  secrets: string[];
  state?: string[];
  manual: boolean;
}
export interface MachineJob {
  repo: string;
  channel: string;
  number: number;
  job: string;
}
export interface MachineView {
  name: string;
  kind: string;
  status: string;
  jobs: MachineJob[];
  build?: number;
  fingerprint?: string;
  labels?: string[];
  addresses?: string[];
  sessions?: boolean;
  host?: string;
  user?: string;
}
export interface HostView {
  alias: string;
  fingerprint: string;
  addresses: string[];
  users: string[];
  online: boolean;
  build: number;
}
export interface QueuedView {
  repo: string;
  channel: string;
  event: string;
  git_ref: string;
  sha: string | null;
  actor: string;
  received: number;
}
export interface RepoDocsView {
  repo: string;
  origin: string;
  default_branch: string;
  awaiting: number;
  queued: number;
  in_progress?: number[];
  paused?: boolean;
  open?: number;
  planning?: number;
  onboarding?: number | null;
}
export interface ClaudeView {
  account: string | null;
  signed_in: number;
  ends: number;
  expires: number;
  error: string | null;
}
export interface CiOverview {
  channels: ChannelView[];
  machines: MachineView[];
  hosts?: HostView[];
  queued?: QueuedView[];
  platforms?: [string, string][];
  repos?: RepoDocsView[];
  build?: number;
  sessions?: SessionView[];
  claims?: ClaimView[];
  claude?: ClaudeView | null;
  asks?: AskView[];
}
export type DocKind = "ticket" | "onboarding";
export type DocState =
  | "open"
  | "ready"
  | "planning"
  | "review"
  | "approved"
  | "in_progress"
  | "done"
  | "merged"
  | "dismissed"
  | "rejected";
export interface DocLink {
  kind: "depends_on" | "related";
  number: number;
  /** The target's repository; absent for the ticket's own. */
  repo?: string;
}
export interface FiledTicket {
  repo: string;
  number: number;
  title: string;
}
export interface TicketComment {
  author: string;
  at: number;
  text: string;
}
export interface TicketSuggestion {
  verdict: "keep" | "dismiss" | "merge" | "plan" | "rewrite";
  into?: number | null;
  reason: string;
  text?: string;
  model: string;
  created: number;
}
export interface TicketReport {
  text: string;
  written: number;
  from_transcript?: boolean;
}
export interface OnboardSpec {
  url: string;
  default_branch: string;
  grants: Record<string, string[]>;
  prerequisites: string[];
}
export interface DocView {
  repo: string;
  number: number;
  kind: DocKind;
  title: string;
  state: DocState;
  source: string;
  created: number;
  changed: number;
  approved?: number | null;
  released?: number | null;
  links?: DocLink[];
  merged?: number[];
  into?: number | null;
  runs_on?: string[];
  placement?: string[];
  body?: string;
  plan_text?: string;
  revision?: number;
  planner?: Planner | null;
  auto_approve?: boolean;
  feedback?: string;
  onboard?: OnboardSpec | null;
  note?: string;
  waits_for?: DocLink[];
  filed?: FiledTicket[];
  comments?: TicketComment[];
  suggestion?: TicketSuggestion;
  report?: TicketReport;
}
export interface TimedLine {
  line?: number;
  at_ms: number;
  took_ms: number;
  text: string;
}
export interface JobTiming {
  lines: number;
  span_ms: number;
  slowest: TimedLine[];
  finished: boolean;
  truncated: boolean;
}
export interface StateVersionView {
  number: number;
  saved?: number;
  bytes?: number;
  files?: number;
}
export interface StateView {
  name: string;
  versions?: StateVersionView[];
}
export interface SessionMachine {
  name: string;
  ssh?: string | null;
  labels?: string[];
  addresses?: string[];
}
export interface SessionView {
  id: number;
  repo: string;
  kind: "plan" | "master";
  doc?: number | null;
  runner: string;
  machines?: SessionMachine[];
  state: "starting" | "running" | "ended" | "failed";
  started: number;
}
export interface RepoView {
  name: string;
  forge: string;
  default_branch: string;
  branch: string;
  channels: ChannelView[];
  head: PipelineView | null;
  jobs_sha: string | null;
  jobs: JobDefView[];
  jobs_note: string;
  machines: MachineView[];
  platforms: [string, string][];
  docs?: DocView[];
  setup?: string[];
}
export interface Planner {
  runner: string;
  omp_session: string;
}
export interface AskView {
  id: number;
  answer?: AskReply[] | null;
}
/** Lines of a job's output, counted from 1 over the lines that have text. */
export type LineSpan = { span: "range"; first: number; last: number | null } | { span: "last"; count: number };

export type CiRequest =
  | { kind: "overview" }
  | { kind: "pipelines"; repo: string; channel: string; before: number | null; limit: number }
  | { kind: "pipeline"; repo: string; number: number }
  | { kind: "find"; repo: string; sha: string }
  | { kind: "rerun"; repo: string; number: number }
  | { kind: "cancel"; repo: string; number: number }
  | {
      kind: "log";
      repo: string;
      number: number;
      job: string;
      tail: number;
      timestamps: boolean;
      lines: LineSpan[];
      pattern: string | null;
      context: number;
    }
  | { kind: "timing"; repo: string; number: number; job: string; top: number }
  | { kind: "repo"; origin: string; sha: string | null; jobs: boolean; setup: boolean }
  | { kind: "docs"; repo: string }
  | { kind: "doc"; repo: string; number: number }
  | {
      kind: "doc_create";
      repo: string;
      doc_kind: DocKind;
      body: string;
      source: string;
      runs_on: string[];
      onboard: OnboardSpec | null;
    }
  | { kind: "doc_done"; repo: string; number: number; report: string }
  | { kind: "reevaluate"; repo: string; number: number }
  | {
      kind: "plan_write";
      repo: string;
      number: number | null;
      title: string;
      plan: string;
      includes: number[];
      runs_on: string[];
      source: string;
      planner: Planner | null;
    }
  | { kind: "session"; id: number }
  | { kind: "queue"; repo: string; nightly: boolean; actor: string }
  | { kind: "states"; repo: string }
  | { kind: "state_delete"; repo: string; name: string; version: number | null }
  | { kind: "claim"; subject: ClaimSubject; holder: ClaimHolder }
  | { kind: "claim_renew"; holder: ClaimHolder }
  | { kind: "claim_release"; holder: ClaimHolder; subject: ClaimSubject | null }
  | { kind: "responsible"; repo: string; number: number }
  | { kind: "advise"; origin: string; facts: string; refresh: boolean }
  | { kind: "ask_post"; holder: ClaimHolder; repo: string; doc: number | null; questions: AskQuestion[] }
  | { kind: "ask_poll"; id: number; holder: ClaimHolder }
  | { kind: "ask_close"; holder: ClaimHolder };

export type CiReply =
  | { kind: "overview"; overview: CiOverview }
  | { kind: "pipelines"; pipelines: PipelineView[] }
  | { kind: "pipeline"; pipeline: PipelineView | null }
  | { kind: "log"; text: string; finished: boolean }
  | { kind: "timing"; timing: JobTiming }
  | { kind: "repo"; repo: RepoView | null; pending?: DocView | null }
  | { kind: "docs"; docs: DocView[] }
  | { kind: "doc"; doc: DocView | null }
  | { kind: "doc_created"; number: number }
  | { kind: "states"; states: StateView[] }
  | { kind: "session"; session: SessionView }
  | { kind: "claim"; claim: ClaimView; ours: boolean }
  | { kind: "responsible"; claim: ClaimView | null }
  | { kind: "ask"; ask: AskView }
  | { kind: "accepted" }
  | { kind: "error"; message: string };

/**
 * Whether `request` may be asked again after a broken exchange: only one that changes nothing.
 * No default branch, so a new request decides.
 */
export function retries(request: CiRequest): boolean {
  switch (request.kind) {
    case "overview":
    case "pipelines":
    case "pipeline":
    case "find":
    case "log":
    case "timing":
    case "repo":
    case "docs":
    case "doc":
    case "session":
    case "responsible":
    case "states":
    // A renewal repeated is harmless.
    case "ask_poll":
      return true;
    case "rerun":
    case "cancel":
    case "queue":
    case "doc_create":
    case "doc_done":
    case "plan_write":
    case "state_delete":
    case "claim":
    case "claim_renew":
    case "claim_release":
    case "ask_post":
    case "ask_close":
    // Each answer that is not kept costs a model call.
    case "advise":
    case "reevaluate":
      return false;
  }
}

/** How long `request` may take: one that waits on the CI's model (up to 90 s) longer than the rest. */
export function answerWithinMs(request: CiRequest): number {
  return request.kind === "reevaluate" || request.kind === "advise" ? MODEL_TIMEOUT_MS : CI_TIMEOUT_MS;
}

/**
 * The lines a `lines` selection names, as `read` takes them: comma-separated `N-M`, `N+K` (K lines
 * from N), `N-` and `N` (to the end), `-K` (the last K). Throws a message to show as it is.
 */
export function parseLineSpans(text: string): LineSpan[] {
  if (text.trim() === "") throw new Error("lines: nothing selected");
  const parts = text.split(",").map((part) => part.trim());
  if (parts.length > MAX_LOG_SPANS) throw new Error(`lines: at most ${MAX_LOG_SPANS} ranges`);
  return parts.map(parseLineSpan);
}

/** The largest line number or count: the wire's `u32`. */
const MAX_LINE = 0xffff_ffff;

function parseLineSpan(part: string): LineSpan {
  const unreadable = (): Error => new Error(`lines: cannot read "${part}"; use 120-180, 120+40, 120-, -60`);
  const number = (text: string): number => {
    const digits = text.trim();
    if (!/^[0-9]+$/.test(digits) || Number(digits) > MAX_LINE) throw unreadable();
    return Number(digits);
  };
  const line = (text: string): number => {
    const n = number(text);
    if (n === 0) throw new Error(`lines: line numbers count from 1 in "${part}"`);
    return n;
  };
  const count = (text: string): number => {
    const n = number(text);
    if (n === 0) throw unreadable();
    return n;
  };
  if (part.startsWith("-")) return { span: "last", count: count(part.slice(1)) };
  const plus = part.indexOf("+");
  if (plus >= 0) {
    const first = line(part.slice(0, plus));
    const last = first + count(part.slice(plus + 1)) - 1;
    if (last > MAX_LINE) throw unreadable();
    return { span: "range", first, last };
  }
  const dash = part.indexOf("-");
  if (dash >= 0) {
    const first = line(part.slice(0, dash));
    const rest = part.slice(dash + 1);
    if (rest.trim() === "") return { span: "range", first, last: null };
    const last = number(rest);
    if (last < first) throw new Error(`lines: ${last} comes before ${first} in "${part}"`);
    return { span: "range", first, last };
  }
  return { span: "range", first: line(part), last: null };
}

export function encodeRequest(request: CiRequest): Uint8Array {
  const bytes = new TextEncoder().encode(JSON.stringify(request));
  if (bytes.length > MAX_CI_REQUEST_BYTES) {
    throw new Error(`the request is ${bytes.length} bytes, more than the CI reads (${MAX_CI_REQUEST_BYTES})`);
  }
  return bytes;
}

/** The CI's reply; its refusal (`error`) is thrown with the CI's message. */
export function decodeReply(bytes: Uint8Array): CiReply {
  let value: unknown;
  try {
    value = bytes.length > MAX_CI_REPLY_BYTES ? undefined : JSON.parse(new TextDecoder().decode(bytes));
  } catch {
    value = undefined;
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("ci: malformed reply");
  }
  const reply = value as { kind?: unknown; message?: unknown };
  if (typeof reply.kind !== "string") throw new Error("ci: malformed reply");
  if (reply.kind === "error") {
    throw new Error(typeof reply.message === "string" ? reply.message : "ci: malformed reply");
  }
  return value as CiReply;
}

/** `url` without the user and password of its authority: a remote may carry a token. */
export function withoutCredentials(url: string): string {
  const at = url.indexOf("://");
  if (at < 0) return url;
  const scheme = url.slice(0, at);
  const rest = url.slice(at + 3);
  const slash = rest.indexOf("/");
  const authority = slash < 0 ? rest : rest.slice(0, slash);
  const path = slash < 0 ? "" : rest.slice(slash);
  const userinfo = authority.lastIndexOf("@");
  const host = userinfo < 0 ? authority : authority.slice(userinfo + 1);
  return `${scheme}://${host}${path}`;
}

/**
 * The state directory: `ZEUGHAUS_STATE_DIR`, else `%LOCALAPPDATA%\zeughaus\state` on Windows,
 * else `$XDG_STATE_HOME/zeughaus` or `~/.local/state/zeughaus`, else `.zeughaus-state`. An empty
 * variable counts as unset.
 */
export function stateDir(env: Record<string, string | undefined>, platform: string): string {
  const set = (key: string): string | undefined => (env[key] ? env[key] : undefined);
  const explicit = set("ZEUGHAUS_STATE_DIR");
  if (explicit) return explicit;
  if (platform === "win32") {
    const local = set("LOCALAPPDATA");
    if (local) return win32.join(local, "zeughaus", "state");
  } else {
    const xdg = set("XDG_STATE_HOME");
    if (xdg) return posix.join(xdg, "zeughaus");
    const home = set("HOME");
    if (home) return posix.join(home, ".local", "state", "zeughaus");
  }
  return ".zeughaus-state";
}

interface ConfigFile {
  path: string;
  /** The file's text; `null` when there is no such file. */
  text: string | null;
}

function parseToml(file: ConfigFile & { text: string }): Record<string, unknown> {
  try {
    return Bun.TOML.parse(file.text) as Record<string, unknown>;
  } catch (e) {
    throw new Error(`${file.path}: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/**
 * The CI to dial: `ZEUGHAUS_CI` when set, else the first of `ci = [..]` in the editor's
 * `zeughaus.toml`, else the `ci` of the runner's `enlist.toml`.
 */
export function pickCiUrl(envCi: string | undefined, zeughaus: ConfigFile, enlist: ConfigFile): string {
  if (envCi) return envCi;
  if (zeughaus.text !== null) {
    const ci = parseToml({ ...zeughaus, text: zeughaus.text }).ci ?? [];
    if (!Array.isArray(ci) || !ci.every((url) => typeof url === "string")) {
      throw new Error(`${zeughaus.path}: ci must be a list of URLs`);
    }
    if (ci.length > 0) return ci[0] as string;
  }
  if (enlist.text !== null) {
    const ci = parseToml({ ...enlist, text: enlist.text }).ci;
    if (typeof ci !== "string") throw new Error(`${enlist.path}: missing field ci`);
    return ci;
  }
  throw new Error(`no CI configured: add ci = [..] to ${zeughaus.path}`);
}

/** The `/ci` URL of the CI at `url`, which must pin the CI's fingerprint. */
export function ciUrl(url: string): string {
  const m = /^weida:\/\/(?:([^/@]*)@)?([^/]+)(?:\/.*)?$/.exec(url);
  if (!m || (m[1] !== undefined && !/^sha256:[0-9a-fA-F]{64}$/.test(m[1]))) {
    throw new Error(`the CI URL ${url} is not valid`);
  }
  if (m[1] === undefined) {
    throw new Error(
      `the CI URL ${url} names no fingerprint (weida://sha256:<fp>@host:port/): a CI that is not pinned could be anyone`,
    );
  }
  return `weida://${m[1]}@${m[2]}${CI_PATH}`;
}

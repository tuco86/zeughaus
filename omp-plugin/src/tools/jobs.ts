// run_jobs: a manual run of jobs from the working tree. `zh job run` takes the snapshot, uploads
// it with its git bundles and waits as ci_wait does; that work exists only in zeughaus-cli's Rust.

import { CLI, run, zhFailure } from "../exec.ts";
import { MAX_MANUAL_JOBS } from "../protocol.ts";
import {
  type Calls,
  type ToolApi,
  expectedMinutesParam,
  needed,
  pathOf,
  say,
  text,
  waitFor,
  waitParam,
  whole,
} from "./common.ts";

/** How long `zh` may take beyond the wait: the snapshot, its upload and the last look. */
const BEYOND_WAIT_SECONDS = 120;
/** `zh job run`'s exit when a running job reached a multiple of its expected time, which its text reports. */
const LATE = 5;

export function register(pi: ToolApi, _calls: Calls): void {
  const z = pi.zod;

  pi.registerTool({
    name: "run_jobs",
    label: "Run jobs",
    description:
      "Run jobs of this repository's pipeline from the current working tree, each in the warm workspace of its place, where the pipeline builds too, so builds and tests are incremental. The checkout at `path` is snapshotted as it is on disk (its commit, the changes to it, untracked files that are not ignored) with the sibling checkouts its Cargo path dependencies point to. Only the named jobs run; a need on a job that is not named is dropped, and no secrets are given. Answers as ci_wait does once the run has settled, or says how to continue with ci_wait. When a running job reaches a multiple of its expected time it answers early, with the job's last lines and what else runs on its machine; the CI stops a job only at its timeout_minutes.",
    parameters: z.object({
      jobs: z
        .array(z.string())
        .min(1)
        .max(MAX_MANUAL_JOBS)
        .describe("Job names: the files of .zeughaus-ci/ without extension, e.g. build-windows-amd64."),
      path: z
        .string()
        .optional()
        .describe("A directory inside the checkout to snapshot. Default: the working directory."),
      wait_seconds: waitParam(
        z,
        "How long this call may take in all, snapshot and upload included. A run that has not settled by then is picked up with ci_wait.",
      ),
      expected_minutes: expectedMinutesParam(z),
    }),
    loadMode: "essential",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const jobs = needed(Array.isArray(params.jobs) ? params.jobs.map(String) : undefined, "jobs");
      const seconds = waitFor(whole(params.wait_seconds));
      const args = ["job", "run", ...jobs, "--path", pathOf(ctx.cwd, text(params.path)), "--wait-seconds", String(seconds)];
      const minutes = whole(params.expected_minutes);
      if (minutes !== undefined) args.push("--expected-minutes", String(minutes));
      const r = await run(pi, CLI, args, ctx.cwd, (seconds + BEYOND_WAIT_SECONDS) * 1000, signal);
      if (r.code === 0 || r.code === LATE) return say(r.stdout);
      throw new Error(zhFailure(r, "run_jobs"));
    },
  });
}

// The data a job keeps from one pipeline to the next (`state = [..]` in its header): ci_state,
// ci_state_get and ci_state_delete (zeughaus-cli/src/ci/tools.rs). `zh state get` downloads, since
// putting the blobs of a store together exists only in zeughaus-cli's Rust.

import { expect } from "../calls.ts";
import { CLI, run, zhFailure } from "../exec.ts";
import type { Zod, ZodType } from "../omp.ts";
import { statesText } from "../text.ts";
import { type Calls, type ToolApi, needed, nowSecs, pathOf, repoParam, say, text, whole } from "./common.ts";

/** How long a download of a store may take before it counts as hung. */
const STATE_GET_MS = 11 * 60_000;

const STORE = "Name of the state store, as ci_state lists it.";

const versionParam = (z: Zod): ZodType =>
  z
    .number()
    .int()
    .min(1)
    .optional()
    .describe("Version: the number of the pipeline that saved it, as ci_state lists it.");

export function register(pi: ToolApi, calls: Calls): void {
  const z = pi.zod;

  pi.registerTool({
    name: "ci_state",
    label: "CI state",
    description:
      "The job state stores of a repository (a job keeps one with `state = [..]` in its header): one line per store with its newest version, its size, files, age and how many versions the CI keeps; with name, one line per version of that store.",
    parameters: z.object({ repo: repoParam(z), name: z.string().optional().describe(STORE) }),
    approval: "read",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const { states } = expect(await calls.ask({ kind: "states", repo }, signal), "states");
      return say(statesText(repo, states, text(params.name), nowSecs()));
    },
  });

  pi.registerTool({
    name: "ci_state_get",
    label: "Get CI state",
    description:
      "Download one version of a job state store into a directory, the newest unless version names one. The directory must be empty or missing.",
    parameters: z.object({
      repo: repoParam(z),
      name: z.string().describe(STORE),
      version: versionParam(z),
      dir: z
        .string()
        .describe(
          "Directory to put the files in, relative to the working directory unless absolute; must be empty or missing.",
        ),
    }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const name = needed(text(params.name), "name");
      const dir = pathOf(ctx.cwd, needed(text(params.dir), "dir"));
      const args = ["state", "get", name, "--dir", dir];
      const version = whole(params.version);
      if (version !== undefined) args.push("--version", String(version));
      const repo = text(params.repo);
      if (repo !== undefined) args.push("--repo", repo);
      const r = await run(pi, CLI, args, ctx.cwd, STATE_GET_MS, signal);
      if (r.code === 0) return say(r.stdout);
      throw new Error(zhFailure(r, "ci_state_get"));
    },
  });

  pi.registerTool({
    name: "ci_state_delete",
    label: "Delete CI state",
    description:
      "Delete one version of a job state store, or the whole store without version. The next run of its job starts from the newest version that is left, or empty.",
    parameters: z.object({ repo: repoParam(z), name: z.string().describe(STORE), version: versionParam(z) }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const name = needed(text(params.name), "name");
      const version = whole(params.version);
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      expect(await calls.ask({ kind: "state_delete", repo, name, version: version ?? null }, signal), "accepted");
      return say(
        version === undefined ? `deleted state ${name} of ${repo}` : `deleted version #${version} of state ${name} of ${repo}`,
      );
    },
  });
}

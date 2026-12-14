// The CI at a glance and the repository of a checkout: ci_status and ci_repo
// (zeughaus-cli/src/ci/tools.rs).

import { askWith, expect } from "../calls.ts";
import { describe, pendingText, statusText } from "../text.ts";
import { type Calls, type ToolApi, nowSecs, pathOf, say, text } from "./common.ts";

export function register(pi: ToolApi, calls: Calls): void {
  const z = pi.zod;

  pi.registerTool({
    name: "ci_status",
    label: "CI status",
    description:
      "The CI at a glance: the CI's build, every channel with its newest pipeline and status, every runner and machine with its state, the build it runs and the jobs on it, the events waiting in the queue, and the platforms (name -> runner or machine). Start here; after a publish, the builds say which hosts updated.",
    parameters: z.object({}),
    approval: "read",
    execute: async (_id, _params, signal) => {
      const { overview } = expect(await calls.ask({ kind: "overview" }, signal), "overview");
      return say(statusText(overview, nowSecs()));
    },
  });

  pi.registerTool({
    name: "ci_repo",
    label: "CI repository",
    description:
      "Which repository of the CI the checkout at `path` (default: the working directory) is, by its origin: the default branch's state, the pipeline of HEAD, the channels, every job of its .zeughaus-ci/ with the runner and place it runs at and whether run_jobs can run it, the runners and the platforms. Start here in a checkout.",
    parameters: z.object({
      path: z.string().optional().describe("A directory inside the checkout. Default: the working directory."),
    }),
    approval: "read",
    loadMode: "essential",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      await calls.configured();
      const checkout = await calls.checkout(pathOf(ctx.cwd, text(params.path)));
      const answer = await askWith(calls, checkout, true, true, signal);
      if (answer.repo) return say(describe(answer.repo, checkout.head));
      if (answer.pending) throw new Error(pendingText(checkout.origin, answer.pending));
      throw new Error(
        `${checkout.origin} is no repository of the CI's ci.toml: its jobs do not run there; onboard_request asks for it to join`,
      );
    },
  });
}

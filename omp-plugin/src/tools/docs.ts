// A repository's tickets: list and read them, propose one to another repository, ask for a
// project to join the CI, and mark the executed one done (zeughaus-cli/src/ci/tools.rs).

import { basename } from "node:path";
import { askWith, expect } from "../calls.ts";
import type { CiRequest, DocView, OnboardSpec } from "../protocol.ts";
import { checkSelector, docText, docsText } from "../text.ts";
import { type Calls, type ToolApi, needed, nowSecs, pathOf, repoParam, say, text, texts, whole } from "./common.ts";

export function register(pi: ToolApi, calls: Calls): void {
  const z = pi.zod;
  const ticket = "Number of the ticket, as docs lists it.";

  pi.registerTool({
    name: "docs",
    label: "Tickets",
    description:
      "The tickets of a repository, one line each, grouped: awaiting review, the queue of approved tickets in the order they run, in progress, planning, open, then the history. A ticket that waits for the tickets it depends on says `(after #n)`.",
    parameters: z.object({ repo: repoParam(z) }),
    approval: "read",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const docs = await readDocs(calls, repo, signal);
      return say(docs.length === 0 ? `no tickets in ${repo}` : docsText(docs, nowSecs()));
    },
  });

  pi.registerTool({
    name: "doc_read",
    label: "Read ticket",
    description:
      "One ticket of a repository with its whole text: number, kind, state, title, where it came from, its age, its links, then its proposal and its plan.",
    parameters: z.object({ repo: repoParam(z), number: z.number().int().min(1).describe(ticket) }),
    approval: "read",
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      const { doc } = expect(await calls.ask({ kind: "doc", repo, number }, signal), "doc");
      if (!doc) throw new Error(`no document #${number} in ${repo}`);
      // The links that point at it come from the others; without them it is still worth reading.
      const all = await readDocs(calls, repo, signal).catch((): DocView[] => []);
      return say(docText(doc, all, nowSecs()));
    },
  });

  pi.registerTool({
    name: "proposal_write",
    label: "Write proposal",
    description:
      "Store a proposal for another repository of the CI, or for a project with an onboarding request: what changed in this project and why, what the receiving project would change, and the checks. It is an open ticket there, which keeps its number through its plan and execution. Name the receiving project by the path of its checkout or by its repository name. Answers with its number.",
    parameters: z.object({
      path: z
        .string()
        .optional()
        .describe(
          "The receiving project's checkout, for example ~/work/git.doodleshnookie.net/tuco86/weida. Not together with repo.",
        ),
      repo: z
        .string()
        .optional()
        .describe("The receiving repository's name as ci_status lists it, instead of path."),
      body: z
        .string()
        .describe(
          "The ticket in Markdown: its first line `# <title>`, then optional `Depends on:` and `Related:` lines (`#12` for a ticket of the receiving repository, `#<repo>-<n>` for another), then the text.",
        ),
      runs_on: z
        .array(z.string())
        .optional()
        .describe(
          'Label selectors of the machines the work needs, one per machine, the first hosts the session; for example ["os=windows"]',
        ),
    }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const body = needed(text(params.body), "body");
      const runsOn = texts(params.runs_on);
      for (const selector of runsOn) checkSelector(selector);
      await calls.configured();
      const path = text(params.path);
      const named = text(params.repo);
      let repo: string;
      if (path !== undefined && named === undefined) {
        const checkout = await calls.checkout(pathOf(ctx.cwd, path));
        const answer = await askWith(calls, checkout, false, false, signal);
        const receiving = answer.repo?.name ?? answer.pending?.repo;
        if (receiving === undefined) {
          throw new Error(
            `${checkout.origin} is no repository of the CI and has no onboarding request; file one with onboard_request from that project, or write PROPOSAL-<source>-<topic>.md into ${checkout.root} when it is not to join the CI`,
          );
        }
        repo = receiving;
      } else if (path === undefined && named !== undefined) {
        repo = named;
      } else {
        throw new Error("name the receiving project: path of its checkout or repo");
      }
      const source = await ownSource(calls, ctx.cwd);
      const request: CiRequest = {
        kind: "doc_create",
        repo,
        doc_kind: "ticket",
        body,
        source,
        runs_on: runsOn,
        onboard: null,
      };
      const { number } = expect(await calls.ask(request, signal), "doc_created");
      return say(`stored ticket #${number} of ${repo}`);
    },
  });

  pi.registerTool({
    name: "onboard_request",
    label: "Onboarding request",
    description:
      "A project the CI does not build asks to join it: stores an onboarding request the owner approves in the editor's Plans tab, after which the CI adds its bot and webhook on the forge, stores the webhook secret, registers the repository and starts its first push pipeline. The body covers the project's purpose, the events it builds on (including `push main of <repo>` to follow another repository), the secrets each event needs, host prerequisites, and whether the project brings its own .zeughaus-ci/. Proposals to the project can be written with proposal_write as soon as the request is stored. Name the project by the path of its checkout or by its forge url.",
    parameters: z.object({
      path: z
        .string()
        .optional()
        .describe("The joining project's checkout; its origin names it. Not together with url."),
      url: z.string().optional().describe("The joining project's forge url, instead of path."),
      name: z.string().describe("The repository name in ci.toml, [a-z0-9][a-z0-9-]*."),
      body: z.string().describe("The request in Markdown, starting with its `# <title>` line."),
      default_branch: z.string().optional().describe("Default: main."),
      grants: z
        .record(z.string(), z.array(z.string()))
        .optional()
        .describe(
          'Secret name to the event patterns it is released to, as ci.toml\'s grants; for example {"DEPLOY_KEY": ["push main"]}',
        ),
      prerequisites: z
        .array(z.string())
        .optional()
        .describe(
          "Host prerequisites the owner sets up by hand, one line each, for example a sudo rule for an install script.",
        ),
    }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const name = needed(text(params.name), "name");
      const body = needed(text(params.body), "body");
      await calls.configured();
      const path = text(params.path);
      const url = text(params.url);
      let origin: string;
      if (path !== undefined && url === undefined) {
        origin = (await calls.checkout(pathOf(ctx.cwd, path))).origin;
      } else if (path === undefined && url !== undefined) {
        origin = url;
      } else {
        throw new Error("name the project that asks to join: path of its checkout or url");
      }
      const source = await ownSource(calls, ctx.cwd);
      const grants: Record<string, string[]> = {};
      if (typeof params.grants === "object" && params.grants !== null) {
        for (const [secret, events] of Object.entries(params.grants)) grants[secret] = texts(events);
      }
      const onboard: OnboardSpec = {
        url: origin,
        default_branch: text(params.default_branch) ?? "main",
        grants,
        prerequisites: texts(params.prerequisites),
      };
      const request: CiRequest = {
        kind: "doc_create",
        repo: name,
        doc_kind: "onboarding",
        body,
        source,
        runs_on: [],
        onboard,
      };
      const { number } = expect(await calls.ask(request, signal), "doc_created");
      return say(
        `onboarding request #${number} for ${name} stored; the owner approves it in the Plans tab of ${name}`,
      );
    },
  });

  pi.registerTool({
    name: "plan_done",
    label: "Plan done",
    description:
      "Mark the ticket this session executed as done, once its work is committed and pushed, with the session's final report. The ticket must be in progress; the tickets its plan includes close with it.",
    parameters: z.object({
      repo: repoParam(z),
      number: z.number().int().min(1).describe(ticket),
      report: z
        .string()
        .describe(
          "The session's final report in Markdown, the same text it ends with: what was done, the verification run with its figures, every target of the plan met or missed, and anything left open or deviating from the plan. It is shown on the ticket after its plan.",
        ),
    }),
    execute: async (_id, params, signal, _onUpdate, ctx) => {
      const number = needed(whole(params.number), "number");
      const report = needed(text(params.report), "report");
      const repo = await calls.repoOrCheckout(ctx.cwd, text(params.repo));
      expect(await calls.ask({ kind: "doc_done", repo, number, report }, signal), "accepted");
      return say(`ticket #${number} of ${repo} is done`);
    },
  });
}

/** Every ticket of `repo`, without their texts. */
async function readDocs(calls: Calls, repo: string, signal?: AbortSignal): Promise<DocView[]> {
  return expect(await calls.ask({ kind: "docs", repo }, signal), "docs").docs;
}

/** The source a ticket of this project names: the directory name of the working directory's checkout. */
async function ownSource(calls: Calls, cwd: string): Promise<string> {
  const root = await calls.toplevel(cwd);
  const name = basename(root);
  if (name === "") throw new Error(`${root} has no name to give as the source`);
  return name;
}

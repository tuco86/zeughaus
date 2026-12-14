import { describe, expect, test } from "bun:test";
import pipelineCases from "../fixtures/pipeline.json";
import type { Ctx, Exec, Pi, ToolDefinition, ToolResult, Zod, ZodType } from "./omp.ts";
import type { CiReply, CiRequest, PipelineView } from "./protocol.ts";
import { pipelineText } from "./text.ts";
import type { Calls, ToolApi } from "./tools/common.ts";
import * as docTools from "./tools/docs.ts";
import * as jobTools from "./tools/jobs.ts";
import * as pipelineTools from "./tools/pipelines.ts";
import * as repoTools from "./tools/repo.ts";
import * as stateTools from "./tools/state.ts";

// pi.zod as far as registering asks: every schema method answers a schema.
const schema: ZodType = new Proxy({} as ZodType, { get: () => () => schema });
const zod: Zod = new Proxy({} as Zod, { get: () => () => schema });

const CWD = "/work/demo";
const ctx = { cwd: CWD } as Ctx;

const view = (name: string): PipelineView => {
  const found = pipelineCases.find((c) => c.name === name);
  if (!found) throw new Error(`no case ${name}`);
  return found.view as unknown as PipelineView;
};

/** Every tool, registered against a CI that `answer` plays and an exec that `run` plays. */
function tools(answer: (request: CiRequest) => CiReply, run: Pi["exec"] = async () => ok("")) {
  const asked: CiRequest[] = [];
  const execs: Array<{ command: string; args: string[]; cwd: string }> = [];
  const registered = new Map<string, ToolDefinition>();
  const pi: ToolApi = {
    zod,
    registerTool: (tool) => {
      registered.set(tool.name, tool);
    },
    exec: (command, args, options) => {
      execs.push({ command, args, cwd: options.cwd });
      return run(command, args, options);
    },
  };
  const calls: Calls = {
    ask: async (request) => {
      asked.push(request);
      return answer(request);
    },
    configured: async () => undefined,
    toplevel: async (dir) => dir,
    checkout: async (dir) => ({ root: dir, origin: "https://forge/demo.git", head: "0123456789abcdef" }),
    repoOrCheckout: async (_cwd, repo) => repo ?? "demo",
  };
  for (const module of [repoTools, pipelineTools, jobTools, docTools, stateTools]) module.register(pi, calls);
  const call = async (name: string, params: Record<string, unknown>): Promise<string> => {
    const tool = registered.get(name);
    if (!tool) throw new Error(`no tool ${name}`);
    const result: ToolResult = await tool.execute("call", params, undefined, undefined, ctx);
    return result.content.map((part) => part.text ?? "").join("");
  };
  return { asked, execs, registered, call };
}

const ok = (stdout: string): Exec => ({ stdout, stderr: "", code: 0, killed: false });

/** Answers a pipeline and nobody responsible; anything else is not expected. */
const pipelineOnly =
  (pipeline: PipelineView) =>
  (request: CiRequest): CiReply => {
    if (request.kind === "pipeline") return { kind: "pipeline", pipeline };
    if (request.kind === "responsible") return { kind: "responsible", claim: null };
    throw new Error(`not asked here: ${request.kind}`);
  };

describe("the tools", () => {
  test("are the nineteen names agents and skills call", () => {
    expect([...tools(() => ({ kind: "accepted" })).registered.keys()].sort()).toEqual([
      "ci_cancel",
      "ci_log",
      "ci_pipeline",
      "ci_pipelines",
      "ci_repo",
      "ci_rerun",
      "ci_run",
      "ci_state",
      "ci_state_delete",
      "ci_state_get",
      "ci_status",
      "ci_timing",
      "ci_wait",
      "doc_read",
      "docs",
      "onboard_request",
      "plan_done",
      "proposal_write",
      "run_jobs",
    ]);
  });
});

describe("ci_pipeline", () => {
  test("answers the pipeline of the checkout's repository as zh prints it", async () => {
    const failed = view("a failed job says why and leads the load");
    const { call, asked } = tools(pipelineOnly(failed));
    expect(await call("ci_pipeline", { number: 7 })).toBe(
      pipelineCases.find((c) => c.name === "a failed job says why and leads the load")?.text as string,
    );
    expect(asked[0]).toEqual({ kind: "pipeline", repo: "demo", number: 7 });
  });
});

describe("ci_wait", () => {
  test("answers at the deadline with how to wait on", async () => {
    const running = view("a running pipeline has no load yet");
    const { call } = tools(pipelineOnly(running));
    expect(await call("ci_wait", { number: 9, wait_seconds: 0 })).toBe(
      `${pipelineText(running)}still running after 0 s; call ci_wait again with repo=demo number=9\nto keep working meanwhile, run \`zh pipeline wait 9 --repo demo\` as a background command; it answers once the pipeline has settled\n`,
    );
  });

  test("a number and a sha together are refused before the CI is asked", async () => {
    const { call, asked } = tools(() => ({ kind: "accepted" }));
    await expect(call("ci_wait", { number: 9, sha: "abcd" })).rejects.toThrow("give either number or sha");
    expect(asked).toHaveLength(0);
  });
});

describe("ci_log", () => {
  test("tail and lines together are refused", async () => {
    const { call, asked } = tools(() => ({ kind: "log", text: "", finished: true }));
    await expect(call("ci_log", { number: 7, job: "build", tail: 5, lines: "1-2" })).rejects.toThrow(
      "give tail or lines, not both",
    );
    await expect(call("ci_log", { number: 7, job: "build", context: 2 })).rejects.toThrow("context goes with pattern");
    expect(asked).toHaveLength(0);
  });

  test("a pattern within lines asks for those spans", async () => {
    const { call, asked } = tools(() => ({ kind: "log", text: "3 boom\n", finished: false }));
    expect(await call("ci_log", { number: 7, job: "build", lines: "1-20, 400+5, -60", pattern: "boom" })).toBe(
      "3 boom\n(the job still runs; more output may follow)\n",
    );
    expect(asked[0]).toEqual({
      kind: "log",
      repo: "demo",
      number: 7,
      job: "build",
      tail: 200,
      timestamps: false,
      lines: [
        { span: "range", first: 1, last: 20 },
        { span: "range", first: 400, last: 404 },
        { span: "last", count: 60 },
      ],
      pattern: "boom",
      context: 0,
    });
  });
});

describe("run_jobs", () => {
  test("runs zh job run in the working directory and answers its output", async () => {
    const { call, execs } = tools(
      () => ({ kind: "accepted" }),
      async () => ok("demo/dev #12 succeeded manual main 0123456\n"),
    );
    expect(await call("run_jobs", { jobs: ["build-linux-amd64"] })).toBe("demo/dev #12 succeeded manual main 0123456\n");
    expect(execs).toEqual([
      {
        command: "zh",
        args: ["job", "run", "build-linux-amd64", "--path", CWD, "--wait-seconds", "540"],
        cwd: CWD,
      },
    ]);
  });

  test("a late job's exit still answers its text", async () => {
    const { call, execs } = tools(
      () => ({ kind: "accepted" }),
      async () => ({ stdout: "late: build\n", stderr: "", code: 5, killed: false }),
    );
    expect(await call("run_jobs", { jobs: ["build", "check"], path: "sub", wait_seconds: 900, expected_minutes: 3 })).toBe(
      "late: build\n",
    );
    expect(execs[0]?.args).toEqual([
      "job",
      "run",
      "build",
      "check",
      "--path",
      `${CWD}/sub`,
      "--wait-seconds",
      "600",
      "--expected-minutes",
      "3",
    ]);
  });

  test("a failure is zh's error line with its hint", async () => {
    const failing = tools(
      () => ({ kind: "accepted" }),
      async () => ({ stdout: "", stderr: "error: job build is named twice\nhint: name it once\n", code: 1, killed: false }),
    );
    await expect(failing.call("run_jobs", { jobs: ["build", "build"] })).rejects.toThrow(
      "job build is named twice\nhint: name it once",
    );
    const missing = tools(
      () => ({ kind: "accepted" }),
      async () => {
        throw new Error("ENOENT");
      },
    );
    await expect(missing.call("run_jobs", { jobs: ["build"] })).rejects.toThrow("zh is not installed here");
  });
});

describe("ci_state_get", () => {
  test("runs zh state get with the directory against the working directory", async () => {
    const { call, execs } = tools(
      () => ({ kind: "accepted" }),
      async () => ok("state corpus #12 of weida: 40 files, 2.5 MB in /work/demo/corpus\n"),
    );
    expect(await call("ci_state_get", { name: "corpus", dir: "corpus", version: 12, repo: "weida" })).toBe(
      "state corpus #12 of weida: 40 files, 2.5 MB in /work/demo/corpus\n",
    );
    expect(execs[0]?.args).toEqual(["state", "get", "corpus", "--dir", `${CWD}/corpus`, "--version", "12", "--repo", "weida"]);
  });
});

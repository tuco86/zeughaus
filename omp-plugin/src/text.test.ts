import { describe, expect, test } from "bun:test";
import claims from "../fixtures/claims.json";
import describeCases from "../fixtures/describe.json";
import docCases from "../fixtures/doc.json";
import docsCases from "../fixtures/docs.json";
import late from "../fixtures/late.json";
import logCases from "../fixtures/log.json";
import pipelineCases from "../fixtures/pipeline.json";
import pipelinesCases from "../fixtures/pipelines.json";
import planHeader from "../fixtures/plan-header.json";
import session from "../fixtures/session.json";
import statesCases from "../fixtures/states.json";
import statusCases from "../fixtures/status.json";
import timingCases from "../fixtures/timing.json";
import type {
  CiOverview,
  ClaimSubject,
  ClaimView,
  DocView,
  JobTiming,
  MachineView,
  PipelineView,
  RepoView,
  SessionView,
  StateView,
} from "./protocol.ts";
import {
  claimText,
  crossed,
  describe as describeRepo,
  docText,
  docsText,
  includesNamed,
  jobTimingText,
  lateBlock,
  lateJob,
  lateReport,
  lateness,
  logText,
  pendingText,
  pipelineText,
  pipelinesText,
  planTitle,
  responsibleText,
  runsOnNamed,
  sessionPeers,
  sessionText,
  statesText,
  statusText,
  timingText,
} from "./text.ts";

// The cases zeughaus-cli's and zeughaus-link's tests run against the Rust originals.

describe("describe", () => {
  for (const c of describeCases) {
    test(c.name, () => {
      expect(describeRepo(c.view as unknown as RepoView, c.head)).toBe(c.text);
    });
  }
});

describe("late report", () => {
  for (const c of late as Array<Record<string, unknown> & { name: string; job: string; now: number }>) {
    test(c.name, () => {
      const view = c.view as PipelineView;
      if (typeof c.error === "string") {
        expect(() => lateJob(view, c.job, c.now)).toThrow(c.error);
        return;
      }
      const machines = (c.machines as MachineView[] | undefined) ?? { error: c.machines_error as string };
      const log = (c.log as string | undefined) ?? { error: c.log_error as string };
      expect(lateReport(view, lateJob(view, c.job, c.now), machines, log)).toBe(c.text as string);
    });
  }
});

describe("session", () => {
  for (const c of session) {
    test(c.name, () => {
      const me = c.session as unknown as SessionView;
      const [runners, others] = sessionPeers(
        me.id,
        c.machines as unknown as MachineView[],
        c.sessions as unknown as SessionView[],
      );
      expect(sessionText(me, runners, others)).toBe(c.text);
    });
  }
});

describe("claims", () => {
  for (const c of claims.claim) {
    test(c.name, () => {
      expect(claimText(c.subject as ClaimSubject, c.claim as ClaimView, c.ours)).toBe(c.text);
    });
  }
  for (const c of claims.responsible) {
    test(`responsible: ${c.name}`, () => {
      expect(responsibleText(c.repo, c.number, c.claim as ClaimView | null)).toBe(c.text);
    });
  }
});

describe("plan header", () => {
  for (const c of planHeader as Array<Record<string, unknown> & { name: string; body: string; title: string }>) {
    test(c.name, () => {
      expect(planTitle(c.body)).toBe(c.title);
      if (typeof c.includes_error === "string") expect(() => includesNamed(c.body)).toThrow(c.includes_error);
      else expect(includesNamed(c.body)).toEqual(c.includes as number[]);
      if (typeof c.runs_on_error === "string") expect(() => runsOnNamed(c.body)).toThrow(c.runs_on_error);
      else expect(runsOnNamed(c.body)).toEqual(c.runs_on as string[]);
    });
  }
});

describe("status", () => {
  for (const c of statusCases) {
    test(c.name, () => {
      expect(statusText(c.overview as unknown as CiOverview, c.now)).toBe(c.text);
    });
  }
});

describe("pipelines", () => {
  for (const c of pipelinesCases) {
    test(c.name, () => {
      expect(pipelinesText(c.repo, c.channel, c.pipelines as unknown as PipelineView[])).toBe(c.text);
    });
  }
});

describe("pipeline", () => {
  for (const c of pipelineCases) {
    test(c.name, () => {
      expect(pipelineText(c.view as unknown as PipelineView)).toBe(c.text);
    });
  }
});

describe("log", () => {
  for (const c of logCases) {
    test(c.name, () => {
      expect(logText(c.log, c.finished)).toBe(c.text);
    });
  }
});

describe("timing", () => {
  for (const c of timingCases as Array<Record<string, unknown> & { name: string; text: string }>) {
    test(c.name, () => {
      const text = c.view
        ? timingText(c.view as PipelineView)
        : jobTimingText(c.repo as string, c.number as number, c.job as string, c.timing as JobTiming);
      expect(text).toBe(c.text);
    });
  }
});

describe("states", () => {
  for (const c of statesCases as Array<Record<string, unknown> & { name: string; repo: string; now: number }>) {
    test(c.name, () => {
      const states = c.states as StateView[];
      const store = c.store as string | undefined;
      if (typeof c.error === "string") expect(() => statesText(c.repo, states, store, c.now)).toThrow(c.error);
      else expect(statesText(c.repo, states, store, c.now)).toBe(c.text as string);
    });
  }
});

describe("docs", () => {
  for (const c of docsCases) {
    test(c.name, () => {
      expect(docsText(c.docs as unknown as DocView[], c.now)).toBe(c.text);
    });
  }
});

describe("doc", () => {
  for (const c of docCases) {
    test(c.name, () => {
      expect(docText(c.doc as unknown as DocView, c.docs as unknown as DocView[], c.now)).toBe(c.text);
    });
  }
});

// Texts zeughaus-cli's Rust gave for the same inputs.

describe("pending onboarding request", () => {
  const request = (state: "open" | "approved", note: string): DocView => ({
    repo: "griasdi",
    number: 3,
    kind: "onboarding",
    title: "Join griasdi",
    state,
    source: "zeughaus",
    created: 0,
    changed: 0,
    note,
  });

  test("an open one names its last failure on one line", () => {
    expect(pendingText("https://git.doodleshnookie.net/tuco86/griasdi.git", request("open", "hook: 404\n  Not Found"))).toBe(
      "https://git.doodleshnookie.net/tuco86/griasdi.git is not in the CI's ci.toml yet: onboarding request #3 for griasdi is open\nlast attempt failed: hook: 404 Not Found",
    );
  });

  test("an approved one is being onboarded", () => {
    expect(pendingText("github.com/tuco86/griasdi", request("approved", ""))).toBe(
      "github.com/tuco86/griasdi is not in the CI's ci.toml yet: onboarding request #3 for griasdi is approved; the CI is onboarding it",
    );
  });
});

describe("lateness", () => {
  const running = (name: string, started: number, expected: number | null) => ({
    name,
    needs: [],
    place: "atik",
    status: "running",
    note: "",
    started,
    finished: null,
    code: null,
    expected_secs: expected,
  });
  const view: PipelineView = {
    repo: "demo",
    number: 7,
    channel: "dev",
    event: "manual",
    git_ref: "main",
    sha: "0123456789abcdef0123456789abcdef01234567",
    status: "running",
    note: "",
    created: 1000,
    finished: null,
    jobs: [running("build", 1000, 60), running("lint", 1100, null)],
  };

  test("a given expected time wins over the measure and covers jobs without one", () => {
    expect(lateness(view, undefined, undefined, 1250).map((l) => [l.job, l.expected, l.given])).toEqual([
      ["build", 60, false],
    ]);
    expect(lateness(view, undefined, 120, 1250).map((l) => [l.job, l.expected, l.given])).toEqual([
      ["build", 120, true],
      ["lint", 120, true],
    ]);
  });

  test("a job is late at each multiple above the one the wait began at", () => {
    const at = (now: number) => crossed(lateness(view, undefined, 60, now), new Map([["build", 2]]));
    expect(at(1165).map((l) => l.job)).toEqual(["lint"]);
    expect(at(1185).map((l) => l.job)).toEqual(["build", "lint"]);
    expect(crossed(lateness(view, "build", undefined, 1059), new Map())).toEqual([]);
  });

  test("a given expected time says so", () => {
    const [late] = lateness(view, "build", 120, 1250);
    const machines: MachineView[] = [
      { name: "atik", kind: "runner", status: "online", jobs: [{ repo: "demo", channel: "dev", number: 7, job: "build" }] },
    ];
    expect(lateBlock(view, late as NonNullable<typeof late>, machines, "x\n")).toBe(
      "late: build on atik: running 250 s, 2x its expected 120 s (given as expected_minutes)\n  atik: runs no other job\n  last lines:\n    x\n",
    );
  });
});

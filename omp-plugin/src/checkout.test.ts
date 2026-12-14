import { describe, expect, test } from "bun:test";
import type { Ci } from "./calls.ts";
import { Checkouts, type Git, checkout } from "./checkout.ts";
import type { Exec } from "./omp.ts";
import type { CiReply, CiRequest, DocView, RepoView } from "./protocol.ts";

const ok = (stdout: string): Exec => ({ stdout, stderr: "", code: 0, killed: false });

/** Checkouts `/w/<name>`, each with the subdirectory `src`, whose origin is `https://forge/<name>.git`. */
const git: Git = {
  isDir: (path) => /^\/w\/[a-z]+(\/src)?$/.test(path),
  run: async (args, dir) => {
    const root = /^\/w\/[a-z]+/.exec(dir)?.[0] ?? "";
    if (args.join(" ") === "rev-parse --show-toplevel") return ok(`${root}\n`);
    if (args.join(" ") === "remote get-url origin") return ok(`https://forge${root.slice(2)}.git\n`);
    return ok("0123456789abcdef0123456789abcdef01234567\n");
  },
};

/** A CI whose repositories are named like the origin's last part; `pending` origins have a request, `unknown` ones nothing. */
function ci(pending: string[] = [], unknown: string[] = []): Ci & { asked: CiRequest[] } {
  const asked: CiRequest[] = [];
  return {
    asked,
    configured: async () => undefined,
    ask: async (request): Promise<CiReply> => {
      asked.push(request);
      if (request.kind !== "repo") throw new Error(`not asked here: ${request.kind}`);
      const name = /\/([a-z]+)\.git$/.exec(request.origin)?.[1] ?? "";
      if (unknown.includes(name)) return { kind: "repo", repo: null, pending: null };
      if (pending.includes(name)) {
        const doc = { repo: `${name}-new`, number: 3, kind: "onboarding", state: "open" } as DocView;
        return { kind: "repo", repo: null, pending: doc };
      }
      return { kind: "repo", repo: { name } as RepoView };
    },
  };
}

describe("repoOrCheckout", () => {
  test("asks the CI once per checkout root", async () => {
    const answers = ci();
    const checkouts = new Checkouts(git, answers);
    expect(await checkouts.repoOrCheckout("/w/alpha/src", undefined)).toBe("alpha");
    expect(await checkouts.repoOrCheckout("/w/alpha", undefined)).toBe("alpha");
    expect(await checkouts.repoOrCheckout("/w/beta", undefined)).toBe("beta");
    expect(answers.asked.map((r) => (r.kind === "repo" ? r.origin : r.kind))).toEqual([
      "https://forge/alpha.git",
      "https://forge/beta.git",
    ]);
    expect(answers.asked[0]).toEqual({
      kind: "repo",
      origin: "https://forge/alpha.git",
      sha: "0123456789abcdef0123456789abcdef01234567",
      jobs: false,
      setup: false,
    });
  });

  test("calls at the same time ask once", async () => {
    const answers = ci();
    const checkouts = new Checkouts(git, answers);
    const names = await Promise.all([
      checkouts.repoOrCheckout("/w/alpha", undefined),
      checkouts.repoOrCheckout("/w/alpha/src", undefined),
    ]);
    expect(names).toEqual(["alpha", "alpha"]);
    expect(answers.asked).toHaveLength(1);
  });

  test("a named repository is not looked up", async () => {
    const answers = ci();
    expect(await new Checkouts(git, answers).repoOrCheckout("/nowhere", "zeughaus")).toBe("zeughaus");
    expect(answers.asked).toHaveLength(0);
  });

  test("a pending onboarding request names its repository and is asked again", async () => {
    const answers = ci(["gamma"]);
    const checkouts = new Checkouts(git, answers);
    expect(await checkouts.repoOrCheckout("/w/gamma", undefined)).toBe("gamma-new");
    expect(await checkouts.repoOrCheckout("/w/gamma", undefined)).toBe("gamma-new");
    expect(answers.asked).toHaveLength(2);
  });

  test("an origin the CI does not know is said so", async () => {
    const checkouts = new Checkouts(git, ci([], ["delta"]));
    await expect(checkouts.repoOrCheckout("/w/delta", undefined)).rejects.toThrow(
      "repo omitted, and https://forge/delta.git is no repository of the CI's ci.toml",
    );
  });
});

describe("checkout", () => {
  test("a path that is no directory is said so before git is asked", async () => {
    await expect(checkout(git, "/w/alpha/README.md")).rejects.toThrow("/w/alpha/README.md is not a directory");
  });

  test("a checkout without an origin cannot name a repository", async () => {
    const bare: Git = {
      isDir: () => true,
      run: async (args) =>
        args[0] === "remote" ? { stdout: "", stderr: "error: No such remote 'origin'", code: 2, killed: false } : ok("/w/x\n"),
    };
    await expect(checkout(bare, "/w/x")).rejects.toThrow("/w/x has no origin remote, so no CI repository can be named");
  });
});

// The git checkout a call works in, and which repository of the CI it is: the CI names a
// repository by a checkout's origin (zeughaus-cli/src/ci/repo.rs `checkout`, tools.rs
// `repo_or_checkout`). The caller passes git and the directory test.

import { type Ci, type RepoAnswer, askWith } from "./calls.ts";
import type { Exec } from "./omp.ts";
import { withoutCredentials } from "./protocol.ts";

/** What reading a checkout takes. */
export interface Git {
  /** `git <args>` in `dir`. */
  run(args: string[], dir: string): Promise<Exec>;
  isDir(path: string): boolean;
}

/** A git checkout, as far as the CI needs to know it. */
export interface Checkout {
  /** The top level of its working tree. */
  root: string;
  /** The `origin` remote without credentials: what names the repository to the CI. */
  origin: string;
  /** The commit HEAD names; `null` while the checkout has no commit. */
  head: string | null;
}

/** The top level of the checkout `dir` is in; throws when it is in none. */
export async function toplevel(git: Git, dir: string): Promise<string> {
  const r = await git.run(["rev-parse", "--show-toplevel"], dir);
  if (r.code !== 0) throw new Error(`${dir} is not inside a git checkout (git rev-parse: ${r.stderr.trim()})`);
  return r.stdout.replace(/[\n\r]+$/, "");
}

/** The origin and HEAD of the checkout at `root`; throws when it has no origin. */
export async function checkoutAt(git: Git, root: string): Promise<Checkout> {
  const remote = await git.run(["remote", "get-url", "origin"], root);
  const origin = remote.code === 0 ? withoutCredentials(remote.stdout.trim()) : "";
  if (origin === "") throw new Error(`${root} has no origin remote, so no CI repository can be named`);
  // `--verify --quiet`: a checkout without a commit is an answer, not git's complaint.
  const rev = await git.run(["rev-parse", "--verify", "--quiet", "HEAD"], root);
  const head = rev.code === 0 && rev.stdout.trim() !== "" ? rev.stdout.trim() : null;
  return { root, origin, head };
}

/** The checkout the directory `dir` is in. */
export async function checkout(git: Git, dir: string): Promise<Checkout> {
  if (!git.isDir(dir)) throw new Error(`${dir} is not a directory`);
  return checkoutAt(git, await toplevel(git, dir));
}

/**
 * The repositories of the checkouts calls worked in, by checkout root: the CI is asked once per
 * checkout, and once for calls that ask at the same time.
 */
export class Checkouts {
  readonly #git: Git;
  readonly #ci: Ci;
  readonly #named = new Map<string, string>();
  readonly #asking = new Map<string, Promise<RepoAnswer>>();

  constructor(git: Git, ci: Ci) {
    this.#git = git;
    this.#ci = ci;
  }

  /** `repo` when the call names one, else the CI's repository of the checkout at `cwd`. */
  async repoOrCheckout(cwd: string, repo: string | undefined): Promise<string> {
    if (repo !== undefined) return repo;
    await this.#ci.configured();
    const at = await checkout(this.#git, cwd);
    const named = this.#named.get(at.root);
    if (named !== undefined) return named;
    let asking = this.#asking.get(at.root);
    if (asking === undefined) {
      asking = askWith(this.#ci, at, false, false).finally(() => this.#asking.delete(at.root));
      this.#asking.set(at.root, asking);
    }
    const answer = await asking;
    if (answer.repo) {
      this.#named.set(at.root, answer.repo.name);
      return answer.repo.name;
    }
    // Not kept: the request's repository is soon a configured one, which the next call should
    // learn of.
    if (answer.pending) return answer.pending.repo;
    throw new Error(`repo omitted, and ${at.origin} is no repository of the CI's ci.toml`);
  }
}

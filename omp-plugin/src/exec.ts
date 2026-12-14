// The programs the plugin runs through omp: git, get-secret, and `zh`, the user CLI, for what only
// zeughaus-cli's Rust does (the Claude sign-in, a manual run's snapshot and upload, a state
// download).

import type { Exec, Pi } from "./omp.ts";

/** The user CLI. */
export const CLI = "zh";

/**
 * Runs a program in `cwd` for at most `ms`, or until `signal` ends it. One that cannot start (not
 * installed) answers like a shell, with 127.
 */
export async function run(
  pi: Pick<Pi, "exec">,
  command: string,
  args: string[],
  cwd: string,
  ms: number,
  signal?: AbortSignal,
): Promise<Exec> {
  const limit = AbortSignal.timeout(ms);
  try {
    const r = await pi.exec(command, args, { cwd, signal: signal ? AbortSignal.any([signal, limit]) : limit });
    return { stdout: r.stdout, stderr: r.stderr, code: r.code, killed: r.killed };
  } catch (e) {
    return { stdout: "", stderr: String(e), code: 127, killed: false };
  }
}

/**
 * Why `zh` gave no answer: its `error:` line without the prefix, with the `hint:` line after it
 * when there is one; else how it ended. `what` names the command for a timeout.
 */
export function zhFailure(r: Exec, what: string): string {
  if (r.code === 127) return `${CLI} is not installed here`;
  const lines = r.stderr.split("\n").map((line) => line.trim());
  const error = lines.find((line) => line.startsWith("error: "));
  if (error !== undefined) {
    const hint = lines.find((line) => line.startsWith("hint: "));
    const message = error.slice("error: ".length);
    return hint === undefined ? message : `${message}\n${hint}`;
  }
  const first = lines.find((line) => line !== "");
  return first || (r.killed ? `${what} timed out` : `${CLI} exited with ${r.code}`);
}

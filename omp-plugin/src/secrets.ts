// Secrets in bash commands. Placeholders are resolved when the command runs, inside a subshell,
// so no value enters the command text omp shows and stores, nor omp's persistent shell:
// `${secret:NAME}` through `zh secret get` from the terminal's documents (a zeughaus terminal's
// token reads them), `${secret:hannes/omp/<doc...>/<FIELD>}` through `get-secret`. `exposes`
// refuses commands that would print a value into the session's transcript.

export const PLACEHOLDER = /\$\{secret:([A-Za-z0-9._\/-]+)\/([A-Za-z_][A-Za-z0-9_]*)\}/g;

/** A secret of the terminal's documents, by its name alone. */
export const BARE = /\$\{secret:([A-Za-z_][A-Za-z0-9_]*)\}/g;

/** The document every path placeholder must be in or below. */
const ROOT = "hannes/omp";

/**
 * The command with its placeholders resolved at run time, a refusal, or `undefined` when it has
 * none. Each distinct NAME or `(path, FIELD)` becomes one variable `ZHS_<NAME>` or
 * `ZHS_<FIELD>` (`_2`, `_3`, ... when taken), in the order they first appear. The command runs
 * in a subshell, so a `cd` or an export in it does not persist.
 */
export function rewrite(command: string): { command: string } | { refused: string } | undefined {
  const found = [
    ...[...command.matchAll(new RegExp(PLACEHOLDER.source, "g"))].map((m) => ({
      at: m.index ?? 0,
      path: m[1] as string | undefined,
      field: m[2],
    })),
    ...[...command.matchAll(new RegExp(BARE.source, "g"))].map((m) => ({
      at: m.index ?? 0,
      path: undefined,
      field: m[1],
    })),
  ].sort((a, b) => a.at - b.at);
  if (found.length === 0) return undefined;
  const vars = new Map<string, string>(); // "NAME" or "path/FIELD" -> variable
  // ZHS__ holds get-secret's export lines.
  const taken = new Set<string>(["ZHS__"]);
  const statements: string[] = [];
  const refs: string[] = [];
  for (const { path, field } of found) {
    if (path !== undefined && path !== ROOT && !path.startsWith(`${ROOT}/`)) {
      return { refused: `only secrets under ${ROOT} resolve in omp sessions: ${path}/${field}` };
    }
    const key = path === undefined ? field : `${path}/${field}`;
    if (vars.has(key)) continue;
    let name = `ZHS_${field}`;
    for (let n = 2; taken.has(name); n++) name = `ZHS_${field}_${n}`;
    taken.add(name);
    vars.set(key, name);
    if (path === undefined) statements.push(`${name}=$(zh secret get ${field}) || exit 1;`);
    else refs.push(`'${name}=secret/${key}'`);
  }
  // `eval "$(get-secret ...)"` would hide a failed read: eval of nothing succeeds.
  if (refs.length > 0) {
    statements.push(`ZHS__=$(get-secret --export ${refs.join(" ")}) || exit 1; eval "$ZHS__"; unset ZHS__`);
  }
  const body = command
    .replace(
      new RegExp(PLACEHOLDER.source, "g"),
      (_whole, path: string, field: string) => `\${${vars.get(`${path}/${field}`)}}`,
    )
    .replace(new RegExp(BARE.source, "g"), (_whole, field: string) => `\${${vars.get(field)}}`);
  return { command: `( ${statements.join(" ")}\n${body}\n)` };
}

export const EXPOSES =
  "That command would print a secret value into this session's transcript, and a value that was seen has to be rotated. Use zh secret exec NAME -- <command>, ${secret:NAME} in the command, or $(zh secret get NAME) inside the command that needs it; zh secret list shows the names.";

/** Commands whose output is a secret value, or a token that reads them. */
const PRINTS = [
  /\bzh\b[^|;&\n]*\bsecret\s+get\b/,
  /\bget-secret\b(?!\s+--(?:fields|list)\b)/,
  /\b(?:bao|vault)\s+(?:kv\s+get|read|token\s+lookup|print\s+token)\b/,
  /ZEUGHAUS_BAO_TOKEN_FILE|\.config\/openbao\//,
];

/**
 * Why `command` is refused, or `undefined`. What a command substitution prints becomes part of
 * the command, not the transcript, so `$(...)` and backtick spans are not looked at.
 */
export function exposes(command: string): string | undefined {
  const outside = withoutSubstitutions(command);
  return PRINTS.some((pattern) => pattern.test(outside)) ? EXPOSES : undefined;
}

/** `command` with every `$(...)` (balanced parentheses) and backtick span blanked. */
function withoutSubstitutions(command: string): string {
  let out = "";
  let i = 0;
  while (i < command.length) {
    if (command.startsWith("$(", i)) {
      let depth = 1;
      i += 2;
      while (i < command.length && depth > 0) {
        if (command[i] === "(") depth++;
        else if (command[i] === ")") depth--;
        i++;
      }
      out += " ";
    } else if (command[i] === "`") {
      const end = command.indexOf("`", i + 1);
      i = end === -1 ? command.length : end + 1;
      out += " ";
    } else {
      out += command[i];
      i++;
    }
  }
  return out;
}

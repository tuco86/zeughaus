import { describe, expect, test } from "bun:test";
import { EXPOSES, exposes, rewrite } from "./secrets.ts";

describe("rewrite", () => {
  test("one variable per document and field, in one subshell with one read", () => {
    const out = rewrite(
      "curl -H \"A: ${secret:hannes/omp/F}\" -H \"B: ${secret:hannes/omp/x/F}\" -d ${secret:hannes/omp/F}",
    );
    expect(out).toEqual({
      command:
        "( ZHS__=$(get-secret --export 'ZHS_F=secret/hannes/omp/F' 'ZHS_F_2=secret/hannes/omp/x/F') || exit 1; eval \"$ZHS__\"; unset ZHS__\n" +
        'curl -H "A: ${ZHS_F}" -H "B: ${ZHS_F_2}" -d ${ZHS_F}\n)',
    });
  });

  test("a placeholder outside hannes/omp is refused", () => {
    expect(rewrite("echo ${secret:hannes/shell/X}")).toEqual({
      refused: "only secrets under hannes/omp resolve in omp sessions: hannes/shell/X",
    });
    expect(rewrite("echo ${secret:hannes/ompx/X}")).toEqual({
      refused: "only secrets under hannes/omp resolve in omp sessions: hannes/ompx/X",
    });
  });

  test("a command without placeholders is left alone", () => {
    expect(rewrite("echo ${HOME} $secret")).toBeUndefined();
  });

  test("a bare name is read with zh secret get", () => {
    expect(rewrite('curl -H "A: ${secret:TOK}"')).toEqual({
      command: '( ZHS_TOK=$(zh secret get TOK) || exit 1;\ncurl -H "A: ${ZHS_TOK}"\n)',
    });
  });

  test("bare names come first, then the get-secret read, sharing the variable names", () => {
    expect(rewrite("x ${secret:hannes/omp/F} ${secret:F} ${secret:G} ${secret:F}")).toEqual({
      command:
        "( ZHS_F_2=$(zh secret get F) || exit 1; ZHS_G=$(zh secret get G) || exit 1; ZHS__=$(get-secret --export 'ZHS_F=secret/hannes/omp/F') || exit 1; eval \"$ZHS__\"; unset ZHS__\n" +
        "x ${ZHS_F} ${ZHS_F_2} ${ZHS_G} ${ZHS_F_2}\n)",
    });
  });
});

describe("exposes", () => {
  test("commands that print a value or the token are refused", () => {
    for (const command of [
      "zh secret get X",
      "zh --json secret get X | jq .",
      "get-secret secret/hannes/shell/X",
      "bao kv get -mount=secret zeughaus/shell",
      'cat "$ZEUGHAUS_BAO_TOKEN_FILE"',
    ]) {
      expect(exposes(command)).toBe(EXPOSES);
    }
  });

  test("values used inside a command, names and the field lists pass", () => {
    for (const command of [
      "X=$(zh secret get X) curl https://example.org",
      "zh secret exec X -- npm publish",
      "zh secret list",
      "get-secret --fields secret/hannes/shell",
      'eval "$(get-secret --export A=secret/hannes/omp/A)"',
      "curl -H \"A: `zh secret get A`\" https://example.org",
    ]) {
      expect(exposes(command)).toBeUndefined();
    }
  });
});

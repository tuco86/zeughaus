# job: a push pipeline runs hello, wide and fails on work-a-runner behind
# work-gw. The CI archives each run's log as it is written: hello's three
# lines a second apart keep their times, wide's 400 columns stay one line,
# the failure's excerpt ends in what it printed, and the shim of a run ends
# once the CI holds the end of its log.
. "$(dirname "$0")/../lib.sh"

n=$(queue_pipeline)
for job in hello wide fails; do
    wait_until 120 job_ended "$n" "$job" || fail "$job of #$n did not end within 120 s"
done
for job in hello wide fails; do
    runner=$(job_field "$n" "$job" .runner)
    [ "$runner" = work-a-runner ] || fail "$job of #$n ran on $runner, not work-a-runner"
done
[ "$(job_field "$n" hello .status)" = succeeded ] || fail "hello of #$n did not succeed"
[ "$(job_field "$n" wide .status)" = succeeded ] || fail "wide of #$n did not succeed"
[ "$(job_field "$n" fails .status)" = failed ] || fail "fails of #$n did not fail"

# The checkout before the job is quiet when it succeeds: the log is what the
# job printed, line for line.
log=$(ci log sim "$n" hello) || fail "zeughaus-ci log of hello failed"
[ "$log" = "$(printf 'hello 1\nhello 2\nhello 3')" ] || fail "hello's log is not its three lines:
$log"

# The times of the three lines, as `zh job log --timestamps` stamps them.
stamped=$(cli job log --repo sim "$n" hello --timestamps) || fail "zh job log of hello failed"
stamps=$(sed -n 's/.*\[+ *\([0-9.]*\)s\] hello [123] *$/\1/p' <<<"$stamped")
[ "$(wc -l <<<"$stamps")" -eq 3 ] || fail "zh job log stamps no three hellos:
$stamped"
awk 'NR > 1 { d = $1 - prev; if (d < 0.7 || d > 1.3) bad = 1 } { prev = $1 } END { exit bad }' \
    <<<"$stamps" || fail "the hellos are not 1.0 s +- 0.3 s apart: $(tr '\n' ' ' <<<"$stamps")"

wide=$(ci log sim "$n" wide) || fail "zeughaus-ci log of wide failed"
grep -qxE 'w{400}' <<<"$wide" || fail "wide's log holds no line of 400 columns:
$wide"

excerpt=$(job_field "$n" fails .excerpt)
last=$(awk 'NF { line = $0 } END { sub(/[[:space:]]+$/, "", line); print line }' <<<"$excerpt")
[ "$last" = boom ] || fail "the excerpt of fails does not end in boom:
$excerpt"

as_root "$CI" test -e "$CI_STATE/ci/pipelines/sim/$n.runs/hello/log/history" ||
    fail "the CI keeps no history of hello's log: $(as_root "$CI" ls -R "$CI_STATE/ci/pipelines/sim/$n.runs/hello")"

terminal=$(job_field "$n" hello '.terminal[2]')
[ -n "$terminal" ] && [ "$terminal" != null ] || fail "the record names no terminal of hello"
wait_until 30 shim_gone "$WORK_A" "$terminal" ||
    fail "the shim of hello (terminal $terminal) still runs on work-a 30 s after hello ended"
pass

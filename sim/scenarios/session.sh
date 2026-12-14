# session: the CI opens a plan session of sim on home-a-hannes. It runs in
# a terminal of hannes on home-a, cloning sim and starting omp there (the
# fake one, through ZEUGHAUS_OMP); the CI archives its log while it runs and
# records how it ended, and its archived log is read back at the CI.
. "$(dirname "$0")/../lib.sh"

opened=$(cli --json session open --runner home-a-hannes --repo sim) || fail "session open failed"
id=$(json .session.id <<<"$opened")
[ "$(json .session.runner <<<"$opened")" = home-a-hannes ] || fail "session $id: $opened"

session_state() {
    cli --json session show "$id" | json .session.state
}
session_ended() {
    [ "$(session_state)" = ended ]
}
# omp runs for 2 s: the state is asked as often as the CI answers.
deadline=$((SECONDS + 60))
state=$(session_state)
while [ "$state" = starting ] && ((SECONDS < deadline)); do
    state=$(session_state)
done
[ "$state" = running ] || fail "the CI never listed session $id running (it was $state)"
as_root "$CI" test -d "$CI_STATE/ci/sessions/$id/log" || fail "the CI keeps no log of session $id"

wait_until 60 session_ended || fail "session $id did not end"
code=$(cli --json session show "$id" | json .session.code)
[ "$code" = 0 ] || fail "session $id ended with code $code"

log=$(cli term read --archived "session-$id" --rows 200) || fail "the CI's log of session $id cannot be read"
grep -qx 'ZEUGHAUS_PLAN_SESSION=sim *' <<<"$log" || fail "session $id's log names no ZEUGHAUS_PLAN_SESSION=sim:
$log"
grep -q '^fake-omp ' <<<"$log" || fail "session $id's log shows no omp:
$log"
pass

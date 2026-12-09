# live-transcript: while slow runs on work-a-runner, desk's editor opens its
# job from the CI page and shows the first line live, through the CI's
# archive of a shim behind work-gw; once the job ends the second line shows
# in the same view, which was not opened again.
. "$(dirname "$0")/../lib.sh"

shot_text() {
    ctl wait-idle >/dev/null
    ctl screenshot "/tmp/$1.png" >/dev/null
    as_root "$DESK" tesseract "/tmp/$1.png" - 2>/dev/null
}

ctl key ctrl+space >/dev/null
ctl type 'CI / Open page' >/dev/null
ctl key enter >/dev/null

n=$(queue_pipeline)
wait_until 90 job_running "$n" slow || fail "slow of #$n did not start running"
link="sim #$n slow"
found() {
    ctl find "$link" | grep -q '^ok '
}
wait_until 20 found || fail "the CI page shows no $link"
# shellcheck disable=SC2046
ctl click $(ctl find "$link" | awk '{ printf "%d %d", $2 + $4 / 2, $3 + $5 / 2 }') >/dev/null
shows() {
    grep -qx "$1" <<<"$(shot_text live-transcript)"
}
wait_until 10 shows 'SLOW FIRST LINE' || fail "the job view of slow shows no first line"
if shows 'SLOW SECOND LINE'; then
    fail "the job view of slow shows its second line while the job sleeps"
fi

wait_until 60 job_ended "$n" slow || fail "slow of #$n did not end"
wait_until 15 shows 'SLOW SECOND LINE' ||
    fail "the job view of slow shows no second line after the job ended"
pass

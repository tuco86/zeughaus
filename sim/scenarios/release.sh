# release: the job release of a push pipeline publishes its output as the
# release of dev, and the CI's HTTPS listener serves it to desk, which pins
# the CI's key: the newest build, a file of it, a refused handshake under a
# wrong pin and a 404 for a file the build lacks.
. "$(dirname "$0")/../lib.sh"

n=$(queue_pipeline)
wait_until 120 job_ended "$n" release || fail "release of #$n did not end within 120 s"
[ "$(job_field "$n" release .status)" = succeeded ] ||
    fail "release of #$n did not succeed: $(job_field "$n" release .note)"
note=$(job_field "$n" release .note)
[[ $note == *"published dev build $n"* ]] || fail "the note of release of #$n names no published build: $note"

fp=$(as_root "$CI" cat "$CI_STATE/endpoint" | sed 's/.*sha256:\([0-9a-f]*\)@.*/\1/')
[[ $fp =~ ^[0-9a-f]{64}$ ]] || fail "no fingerprint in the CI's endpoint: $(as_root "$CI" cat "$CI_STATE/endpoint")"
releases=https://$CI_IP:7451/releases/sim/dev

# curl on desk against the listener, its key pinned to `$1` (hex).
fetch() {
    local pin=$1
    shift
    as_user "$DESK" hannes sh -c \
        'pin64=$(perl -e '\''print pack("H*", $ARGV[0])'\'' "$1" | base64); shift
        exec curl -fsS -k --pinnedpubkey "sha256//$pin64" "$@"' fetch "$pin" "$@"
}

latest=$(fetch "$fp" "$releases/latest") || fail "desk could not read $releases/latest"
[ "$latest" = "$n" ] || fail "$releases/latest says $latest, not $n"
greeting=$(fetch "$fp" "$releases/$n/greeting.txt") || fail "desk could not read greeting.txt of build $n"
[ "$greeting" = "build $n" ] || fail "greeting.txt of build $n says: $greeting"

wrong=$(printf '0%.0s' $(seq 64))
if fetch "$wrong" "$releases/latest" >/dev/null 2>&1; then
    fail "desk read $releases/latest under a wrong pin"
fi
code=$(fetch "$fp" -s -o /dev/null -w '%{http_code}' "$releases/$n/nothing" 2>/dev/null || true)
[ "$code" = 404 ] || fail "$releases/$n/nothing answered $code, not 404"

# The pipeline's other jobs run on: the next scenario starts from an idle CI.
settled() {
    [ "$(pipeline_field "$n" .status)" != running ]
}
wait_until 180 settled || fail "#$n still runs 180 s after its release"
pass

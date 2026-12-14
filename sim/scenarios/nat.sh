# nat: work-a's daemon listens nowhere and sits behind work-gw; desk opens,
# types into and reads a shell there through the CI, while nothing of desk
# reaches work-a directly, not even a port that is open there.
. "$(dirname "$0")/../lib.sh"

route=$(cli host list | grep '^work-a ') || fail "host list lists no work-a"
[[ $route == *" ci "* ]] || fail "desk takes no CI route to work-a: $route"

n=$(cli term open --host work-a) || fail "term open on work-a failed"
cli term send --host work-a "$n" 'echo nat-marker' >/dev/null || fail "term send failed"
wait_until 15 dump_shows work-a - "$n" nat-marker ||
    fail "terminal $n of work-a does not show nat-marker"

# A port open on work-a, which work-a itself reaches.
spawn_as "$WORK_A" root nc -l -k -p 7461
trap 'as_root "$WORK_A" pkill -f "nc -l -k -p 7461" || true' EXIT
wait_until 5 as_root "$WORK_A" nc -z -w1 127.0.0.1 7461 || fail "no listener on work-a"
if as_root "$DESK" nc -z -w2 "$WORK_A_IP" 7461; then
    fail "desk reached a TCP port of work-a directly"
fi
if as_root "$DESK" nc -u -z -w1 "$WORK_A_IP" "$DAEMON_PORT"; then
    fail "desk reached UDP $DAEMON_PORT of work-a directly"
fi
pass

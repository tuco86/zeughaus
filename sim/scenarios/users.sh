# users: home-a's daemon runs as root under systemd and starts each user's
# processes in that user's systemd manager. The default runner is zeughaus
# of home-a: its job runs as uid 1001, its shim is a unit of zeughaus's
# manager, and desk's key, which reaches hannes there, cannot read it.
. "$(dirname "$0")/../lib.sh"

n=$(queue_pipeline)
wait_until 90 job_running "$n" whoami || fail "whoami of #$n did not start running"
[ "$(job_field "$n" whoami .runner)" = home-a-zeughaus ] ||
    fail "whoami ran on $(job_field "$n" whoami .runner), not home-a-zeughaus"
terminal=$(job_field "$n" whoami '.terminal[2]')
[ "$(job_field "$n" whoami '.terminal[1]')" = zeughaus ] ||
    fail "the terminal of whoami is $(job_field "$n" whoami .terminal)"

units=$(as_root "$HOME_A" systemctl --user -M zeughaus@ list-units --no-legend --plain \
    'zeughaus-shim-*') || fail "systemctl --user -M zeughaus@ failed"
grep -q "^zeughaus-shim-$terminal.service " <<<"$units" ||
    fail "zeughaus's manager runs no unit of shim $terminal: $units"

if out=$(cli term read --host home-a --user zeughaus "$terminal" 2>&1); then
    fail "desk's key read terminal $terminal of zeughaus on home-a: $out"
fi
grep -qi denied <<<"$out" || fail "reading zeughaus's terminal was not denied: $out"

wait_until 60 job_ended "$n" whoami || fail "whoami of #$n did not end"
log=$(ci log sim "$n" whoami) || fail "no log of whoami"
grep -qx 'uid=1001' <<<"$log" || fail "whoami's log says no uid=1001:
$log"
pass

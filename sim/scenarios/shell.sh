# shell: desk opens a shell on home-b (direct root daemon), types into it
# and reads it back; the shell outlives a restart of home-b's daemon, which
# saves and execs itself on SIGUSR1, and takes typing again afterwards.
. "$(dirname "$0")/../lib.sh"

n=$(cli term spawn --host home-b) || fail "term spawn on home-b failed"
cli term send --host home-b "$n" 'echo marker-1' >/dev/null || fail "term send failed"
wait_until 10 dump_shows home-b - "$n" marker-1 ||
    fail "terminal $n of home-b does not show marker-1"

as_root "$HOME_B" pkill -USR1 -f "^$ZH/zeughausd serve"
# The daemon answers again once it bound its listener anew.
wait_until 10 dump_shows home-b - "$n" marker-1 ||
    fail "terminal $n of home-b was not read back within 10 s of the daemon's restart"
cli term send --host home-b "$n" 'echo marker-2' >/dev/null ||
    fail "term send after the restart failed"
wait_until 10 dump_shows home-b - "$n" marker-2 ||
    fail "terminal $n of home-b does not show marker-2 after the restart"
pass

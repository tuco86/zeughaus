# editor: desk's headless editor works with the terminals of the hosts it
# reaches. A shell tab of home-a split through the palette gets a new
# terminal on home-a beside it, and what is typed into that pane shows in
# the screenshot. A second editor that takes control with Ctrl+Shift+T
# holds the terminal's lease: the first one's typing no longer reaches it.
. "$(dirname "$0")/../lib.sh"

shot() {
    ctl screenshot "/tmp/$1.png" >/dev/null
    as_root "$DESK" tesseract "/tmp/$1.png" - 2>/dev/null
}

# The X and Y of the middle of the widget whose text is `$1`.
middle_of() {
    local found
    found=$(ctl find "$1") || return 1
    awk '$1 == "ok" { printf "%d %d\n", $2 + $4 / 2, $3 + $5 / 2; ok = 1 } END { exit !ok }' \
        <<<"$found"
}

home_a_terminals() {
    cli term list --host home-a | awk '$3 == "running" { print $1 }' | sort
}

first=$(cli term spawn --host home-a) || fail "term spawn on home-a failed"
label="hannes@home-a: ~"
wait_until 20 middle_of "$label" || fail "the editor shows no tab $label"
# shellcheck disable=SC2046
ctl click $(middle_of "$label") >/dev/null
ctl wait-idle >/dev/null
before=$(home_a_terminals)

ctl key ctrl+space >/dev/null
ctl type 'Pane / Split Horizontal' >/dev/null
ctl key enter >/dev/null
new_terminal() {
    comm -13 <(printf '%s\n' "$before") <(home_a_terminals) | grep -q .
}
wait_until 20 new_terminal || fail "the split made no terminal on home-a"
split=$(comm -13 <(printf '%s\n' "$before") <(home_a_terminals) | head -1)

# A split leaves the focus where it was: the new pane, on the right, is
# clicked before typing.
ctl wait-idle >/dev/null
ctl click 960 400 >/dev/null
ctl type 'echo hi' >/dev/null
ctl key enter >/dev/null
wait_until 10 dump_shows home-a - "$split" hi || fail "terminal $split of home-a does not show hi"
ctl wait-idle >/dev/null
grep -qx 'hi' <<<"$(shot editor-split)" || fail "the screenshot of the split shows no hi"

# The second editor, as the same user, takes control of the first
# terminal's pane.
second=/tmp/zh2.sock
spawn_as "$DESK" hannes sh -c "exec $ZH/zeughaus --headless --control $second >/var/log/zh/editor2.log 2>&1"
wait_until 30 as_user "$DESK" hannes test -S "$second" || fail "the second editor serves no socket"
CTL=$second
wait_until 20 middle_of "$label" || fail "the second editor shows no tab $label"
# shellcheck disable=SC2046
ctl click $(middle_of "$label") >/dev/null
ctl wait-idle >/dev/null
ctl click 320 400 >/dev/null
ctl key ctrl+shift+t >/dev/null
ctl type 'echo second-holds' >/dev/null
ctl key enter >/dev/null
wait_until 10 dump_shows home-a - "$first" second-holds ||
    fail "the second editor's typing did not reach terminal $first"

CTL=$CTL_SOCKET
ctl click 320 400 >/dev/null
ctl type 'echo first-typed' >/dev/null
ctl key enter >/dev/null
sleep 2
if dump_shows home-a - "$first" first-typed; then
    fail "the first editor's typing reached terminal $first while the second held control"
fi
CTL=$second
ctl quit >/dev/null || true
pass

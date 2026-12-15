#!/usr/bin/env bash
# sim/run.sh <scenario>|all: runs scenarios against the machines sim/up.sh
# started. Each prints `PASS <name>`, or says what differed and fails; `all`
# runs every one and fails when one did.

. "$(dirname "$0")/lib.sh"

ALL="topology shell nat users job release live-transcript session editor"

run() {
    local script=$SIM_DIR/scenarios/$1.sh
    if [ ! -f "$script" ]; then
        say "no scenario $1; there are: $ALL"
        return 2
    fi
    SCENARIO=$1 bash "$script"
}

case ${1:-} in
    "")
        echo "usage: sim/run.sh <scenario>|all (scenarios: $ALL)" >&2
        exit 2
        ;;
    all)
        failed=""
        started=$SECONDS
        for name in $ALL; do
            run "$name" || failed="$failed $name"
        done
        say "all in $((SECONDS - started)) s"
        if [ -n "$failed" ]; then
            say "failed:$failed"
            exit 1
        fi
        ;;
    *)
        run "$1"
        ;;
esac

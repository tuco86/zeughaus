#!/bin/sh
# /// ci
# on = ["push main"]
# machine = "work-a-runner"
# ///
# Three lines a second apart, whose times the archived log keeps, and an
# artifact.
set -eu
for i in 1 2 3; do
    echo "hello $i"
    sleep 1
done
echo hello > "$CI_OUTPUT/a.txt"

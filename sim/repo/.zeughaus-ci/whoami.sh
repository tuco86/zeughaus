#!/bin/sh
# /// ci
# on = ["push main"]
# ///
# Runs on the default runner, a user of a host whose daemon runs as root:
# the uid says which user the job ran as, and the pause leaves time to find
# its shim.
echo "uid=$(id -u)"
sleep 20

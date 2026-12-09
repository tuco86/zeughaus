#!/bin/sh
# The omp of the simulation's agent sessions (ZEUGHAUS_OMP): says what it
# was started with, so the session's log shows it, and ends.
echo "fake-omp $*"
env | grep '^ZEUGHAUS_' | sort
sleep 2
exit 0

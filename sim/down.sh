#!/usr/bin/env bash
# Removes every machine of the simulation, their links with them, and its
# state directory. The images and the build stay for the next sim/up.sh.

. "$(dirname "$0")/lib.sh"

for name in $CONTAINERS; do
    podman rm -f -t 0 "$name" >/dev/null 2>&1 || true
done
# The machines wrote as users of their own, which are subordinate ids here.
if [ -d "$STATE" ]; then
    podman unshare rm -rf "$STATE"
fi

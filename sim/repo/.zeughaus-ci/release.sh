#!/bin/sh
# /// ci
# on = ["push main"]
# publish = true
# ///
# A release of the channel: one file naming the pipeline.
set -eu
test "$CI_CHANNEL" = dev
echo "build $CI_PIPELINE" > "$CI_OUTPUT/greeting.txt"

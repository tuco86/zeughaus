#!/bin/sh
# /// ci
# on = ["push main", "tag v*", "nightly"]
# platform = "linux-arm64"
# image = "trixie"
# timeout_minutes = 120
# ///
# The linux-arm64 release archive, built natively in an Apple `container` on
# atik. Its zeughaus-cli is also the tool publish.sh bundles the release
# with, on sadala (aarch64).
set -eu

. "$CI_WORKSPACE/.zeughaus-ci/build.sh"
cargo_env

step cargo build --locked --release -p zeughaus -p zeughausd -p zeughaus-cli -p zeughaus-ci
stage_dir
stage_linux_share
for bin in zeughaus zeughausd zeughaus-cli zeughaus-ci; do
    cp "$CARGO_TARGET_DIR/release/$bin" "$stage/"
done
step stamp_build "$CARGO_TARGET_DIR/release/zeughaus-cli" "$stage/zeughausd" "$stage/zeughaus-cli" "$stage/zeughaus-ci"
step pack_tar

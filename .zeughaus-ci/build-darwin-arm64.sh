#!/bin/sh
# /// ci
# on = ["push main", "tag v*", "nightly"]
# platform = "darwin-arm64"
# secrets = ["ZEUGHAUS_MACOS_SIGNING_P12", "ZEUGHAUS_MACOS_SIGNING_PASSWORD"]
# timeout_minutes = 120
# ///
# The darwin-arm64 release archive, built on atik's host: the editor as
# Zeughaus.app, the daemon, the command line and the CI. publish.sh bundles
# the archive; the editor replaces its app from it. All are signed with the
# certificate from the job's secrets, or ad-hoc in a manual run, under fixed
# identifiers; the app last, since the stamp changes the binary inside it.
set -eu

. "$CI_WORKSPACE/.zeughaus-ci/build.sh"
cargo_env
macos_signing_begin

triple=aarch64-apple-darwin
stage_dir
stage_share deploy/macos/net.doodleshnookie.zeughausd.plist
step sh deploy/macos-app.sh "$stage" "$triple"
release=$CARGO_TARGET_DIR/$triple/release
cp "$release/zeughausd" "$release/zh" "$release/zeughaus-ci" "$stage/"
step stamp_build "$release/zh" "$stage/Zeughaus.app/Contents/MacOS/zeughaus" "$stage/zeughausd" "$stage/zh" "$stage/zeughaus-ci"
step macos_sign net.doodleshnookie.Zeughaus "$stage/Zeughaus.app"
step pack_tar

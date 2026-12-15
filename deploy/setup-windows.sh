#!/bin/sh
# Sets up a Windows host for zeughausd and installs the latest dev build on
# it, over ssh from a unix workstation. The host updates itself from the dev
# channel afterwards; nothing is built from this checkout.
#
#   1. with --setup, once per host: deploy/windows/setup.ps1 (the root
#      C:\zeughaus readable by the building account only, the move from the
#      boot task to the service, "Log on as a batch job" for the served
#      accounts, ZEUGHAUS_STATE_DIR and maintain.toml of the building
#      account, PowerShell as sshd's shell, the firewall rule) and
#      vm/win11/toolchain.ps1 -CacheRoot C:\zeughaus -Shared (MSVC Build
#      Tools, Git, CMake, LLVM, Rust), which the CI jobs the host builds
#      need;
#   2. the newest windows-amd64 archive of the dev channel, downloaded here
#      from the CI's HTTPS listener (its key pinned, as deploy/bootstrap.sh
#      does) and checked against the build's SHA256SUMS;
#   3. the archive and deploy/windows/bootstrap.ps1 into C:\zeughaus\src,
#      and the script run there: it has the archive's zeughausd.exe install
#      itself, zh.exe and zeughaus.exe into C:\Program Files\zeughaus and
#      register and (re)start the service zeughausd (`install windows`);
#      the archive is removed afterwards.
#
#   deploy/setup-windows.sh [--setup] <ssh-host>
#
# ZH_UPDATES_URL (default https://10.8.0.1:7445/releases/zeughaus) and
# ZH_UPDATES_PIN (default the CI's key, sha256:<hex>) name the releases and
# the key, as --url and --pin of deploy/bootstrap.sh do.
#
# Where the service listens, which CI it parks at, which accounts it serves
# and which keys reach them is %ProgramData%\zeughausd\zeughausd.toml on the
# host, written by hand. The ssh host logs in as an administrator.
#
# The service runs as LocalSystem and starts each served account's worker
# and terminals as that account. An update ends the service, whose failure
# actions start the new binary 5 s later. Logs: zeughausd.log in
# %ProgramData%\zeughausd and in each served account's state directory.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
setup=
host=
url=${ZH_UPDATES_URL:-https://10.8.0.1:7445/releases/zeughaus}
pin=${ZH_UPDATES_PIN:-sha256:d1a2d23d03d289b44b89e2bea86eb307db5463a7e3983264800ee4fdf22d3fed}
channel=dev

usage() {
    printf 'usage: %s [--setup] <ssh-host>\n' "$0" >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
    --setup) setup=1 ;;
    -*) usage ;;
    *)
        [ -z "$host" ] || usage
        host=$1
        ;;
    esac
    shift
done
[ -n "$host" ] || usage

say() { printf '[deploy] %s\n' "$*"; }
# Windows OpenSSH's scp addresses drives as /C:/...; its shell is PowerShell
# once setup.ps1 ran.
run_ps1() { ssh -o BatchMode=yes "$host" "powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File $*"; }
# The CI's certificate is self-signed: curl checks its public key against
# the pin and stops before any data on a mismatch, whatever -k says.
pin64=$(perl -e 'print pack("H*", $ARGV[0])' "${pin#sha256:}" | base64)
get() { curl -fsS -k --pinnedpubkey "sha256//$pin64" "$@"; }

if [ -n "$setup" ]; then
    say "setting up $host"
    scp -q -o BatchMode=yes "$root/deploy/windows/setup.ps1" "$root/vm/win11/toolchain.ps1" \
        "$host:/C:/Windows/Temp/"
    run_ps1 'C:\Windows\Temp\setup.ps1'
    say "toolchain (minutes)"
    run_ps1 'C:\Windows\Temp\toolchain.ps1 -CacheRoot C:\zeughaus -Shared'
fi

say "downloading the latest $channel build from $url"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
build=$(get "$url/$channel/latest" | tr -d '[:space:]')
[ -n "$build" ] || {
    say "$url/$channel/latest is empty" >&2
    exit 1
}
get -o "$tmp/SHA256SUMS" "$url/$channel/$build/SHA256SUMS"
line=$(grep -- '-windows-amd64\.zip$' "$tmp/SHA256SUMS" | head -n 1 || true)
[ -n "$line" ] || {
    say "build $build has no archive for windows-amd64" >&2
    exit 1
}
file=$(printf '%s\n' "$line" | awk '{ print $2 }')
file=${file#\*}
get -o "$tmp/$file" "$url/$channel/$build/$file"
printf '%s\n' "$line" >"$tmp/line"
(cd "$tmp" && sha256sum -c line)

say "installing build $build"
scp -q -o BatchMode=yes "$root/deploy/windows/bootstrap.ps1" "$tmp/$file" "$host:/C:/zeughaus/src/"
status=0
run_ps1 "C:\\zeughaus\\src\\bootstrap.ps1 -Archive C:\\zeughaus\\src\\$file -Channel $channel" || status=$?
ssh -o BatchMode=yes "$host" "powershell -NoLogo -NoProfile -Command Remove-Item -Force C:\\zeughaus\\src\\$file"
[ "$status" -eq 0 ] || exit "$status"
say "done"

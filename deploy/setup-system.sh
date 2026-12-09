#!/bin/sh
# Sets up this workstation for the `system` profile: one root zeughausd that
# serves the invoking user and the CI user `zeughaus`, which executes CI
# jobs in rootless containers and the Windows VM. Run as the invoking user;
# everything that needs root goes through sudo. Idempotent.
#
#   deploy/setup-system.sh
#
#   1. packages (podman, passt, qemu-user-static);
#   2. /var/lib/zeughaus as its own btrfs subvolume, so snapper's snapshots
#      of `@` do not pin the job caches;
#   3. the CI user, its subordinate ids;
#   4. resource limits of the user's slice;
#   5. the user's directories (the VM's disk images in ~/vm/win11) and ssh
#      key;
#   6. deploy/bootstrap.sh as root: the latest dev build's `install system`
#      puts zeughausd, zeughaus-cli and the editor in /usr/local/bin, the
#      system unit, the VM scripts in /usr/local/lib/zeughausd/vm/win11, the
#      ssh config of the VM's guest in /etc/ssh/ssh_config.d, linger for
#      every mapped user, and starts or reloads the daemon. From then on the
#      daemon updates itself.
#
# Who the daemon serves is /var/lib/zeughausd/zeughausd.toml, written by
# hand: `[[allow]]` entries for the editors' keys and a `[[ci]]` entry with
# `users = ["zeughaus"]` for the CI (deploy/runner/enlist.toml.example says
# what the CI user's worker needs besides). The install reads it, so write
# it first and run this again after changing who is mapped.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
run_user=zeughaus
run_home=/var/lib/zeughaus
state=/var/lib/zeughausd

say() { printf '[system] %s\n' "$*"; }
[ $# -eq 0 ] || {
    printf 'usage: %s\n' "$0" >&2
    exit 2
}

SUDO="sudo"

# Runs a command as the CI user with its own HOME, from `/`: the invoking
# user's checkout is not readable by that user.
as_user() { (cd / && $SUDO -u "$run_user" -H "$@"); }

say "1/6 packages"
$SUDO pacman -S --needed --noconfirm podman passt qemu-user-static qemu-user-static-binfmt

say "2/6 storage"
if [ ! -d "$run_home" ]; then
    $SUDO btrfs subvolume create "$run_home"
fi

say "3/6 user"
if ! id "$run_user" >/dev/null 2>&1; then
    $SUDO useradd --system --home-dir "$run_home" --no-create-home \
        --shell /bin/bash --user-group "$run_user"
    $SUDO usermod --add-subuids 200000-265535 --add-subgids 200000-265535 "$run_user"
    $SUDO chown "$run_user:$run_user" "$run_home"
    $SUDO chmod 0750 "$run_home"
fi

say "4/6 resource limits"
# QEMU, podman and every job live in this slice: the desktop keeps
# priority even when no game is running.
$SUDO systemctl set-property "user-$(id -u "$run_user").slice" \
    CPUWeight=20 IOWeight=20 MemoryHigh=32G

say "5/6 directories, ssh"
as_user mkdir -p "$run_home/vm/win11"
as_user install -d -m700 "$run_home/.ssh"
# qcow2 files on btrfs need nodatacow (vm/win11/vm.sh); the flag only
# takes effect on a directory that holds no image yet.
if [ -z "$($SUDO ls -A "$run_home/vm/win11")" ]; then
    $SUDO chattr +C "$run_home/vm/win11"
fi
if ! $SUDO test -f "$run_home/.ssh/id_ed25519"; then
    as_user ssh-keygen -q -t ed25519 -N '' -f "$run_home/.ssh/id_ed25519"
fi

say "6/6 install from the dev channel"
if ! $SUDO test -f "$state/zeughausd.toml"; then
    say "no $state/zeughausd.toml: the daemon serves nobody until it names its users"
fi
# The daemon writes local.json anew at every start, once it is bound.
mtime() { $SUDO stat -c %.9Y "$state/local.json" 2>/dev/null || echo none; }
before=$(mtime)
$SUDO -H sh "$root/deploy/bootstrap.sh" system

i=0
while [ "$(mtime)" = "$before" ]; do
    i=$((i + 1))
    if [ "$i" -gt 60 ]; then
        say "the daemon wrote no $state/local.json within 60 s" >&2
        $SUDO journalctl -u zeughausd -n 40 --no-pager >&2 || true
        exit 1
    fi
    sleep 1
done
say "serving: $($SUDO cat "$state/local.json")"

#!/bin/sh
# Sets up the CI and the host daemon on sadala (aarch64 Ubuntu) over ssh,
# from a workstation. The CI runs as its own system user with its own state;
# the daemon runs as root and starts the worker of the CI user `zeughaus`,
# so the CI's secrets and the jobs and shells never share a uid:
#
#   zeughaus-ci  /var/lib/zeughaus-ci  `zeughaus-ci serve` (weida 10.8.0.1:7444,
#                                      webhooks 127.0.0.1:8686 behind Caddy)
#   root         /var/lib/zeughausd    `zeughausd serve` (10.8.0.1:7443), host
#                                      `sadala`, parked at the CI
#   zeughaus     /var/lib/zeughaus     its worker, the CI's runner `sadala`
#
#   deploy/setup-sadala.sh --ci-toml <file>   first setup
#   deploy/setup-sadala.sh                    repeat: units, files, wrapper
#
# The binaries come from the dev channel through deploy/bootstrap.sh and
# update themselves from then on; nothing is built or copied from this
# checkout. Needs `sudo -n` on sadala. Idempotent.
#
#   1. with --ci-toml: users, the CI's linger and state directory, trust for
#      this workstation's editor certificate, ci.toml, and the CI's OpenBao
#      credential;
#   2. the CI's bin directory, /var/www/zeughaus-updates, each user's
#      Storage Box sub-account at <home>/storage (storagebox-mount-setup,
#      sadala's own helper in /usr/local/sbin) and the links of the CI's
#      artifact store, its release shelf and the worker's blob cache into
#      it; a CI binary an
#      older install left in /usr/local/lib/zeughaus moves to its bin, and
#      the old path becomes a symlink to it, so a process still running from
#      there finds an executable;
#   3. the CI: bootstrap `ci`, then the wrapper /usr/local/bin/zeughaus-ci;
#   4. the daemon: with --ci-toml, zeughausd.toml and the worker's
#      enlist.toml where none exists; then bootstrap `system` as root;
#   5. the old /usr/local/lib/zeughaus removed, the CI's endpoint and the
#      daemon's local.json printed. The CI's ci.toml names the host by the
#      `fingerprint` in local.json ([hosts.sadala]).
#
# Needs a client certificate of the editor in
# ${XDG_STATE_HOME:-~/.local/state}/zeughaus/client.pem with --ci-toml.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
host=sadala
old_lib=/usr/local/lib/zeughaus
ci_home=/var/lib/zeughaus-ci
run_home=/var/lib/zeughaus
# The state directories of the root daemon and of the CI user's worker.
daemon_state=/var/lib/zeughausd
worker_state=$run_home/.local/state/zeughaus
client_pem=${XDG_STATE_HOME:-$HOME/.local/state}/zeughaus/client.pem

say() { printf '[sadala] %s\n' "$*"; }
usage() {
    printf 'usage: %s [--ci-toml <file>]\n' "$0" >&2
    exit 2
}

ci_toml=
while [ $# -gt 0 ]; do
    case "$1" in
    --ci-toml)
        [ $# -ge 2 ] || usage
        ci_toml=$2
        shift
        ;;
    *) usage ;;
    esac
    shift
done

remote() { ssh -o BatchMode=yes "$host" "$@"; }
upload() { scp -q -o BatchMode=yes "$1" "$host:$2"; }

# The modification time of a remote file, `none` while it does not exist.
mtime() { remote "sudo -n stat -c %.9Y $1 2>/dev/null || echo none"; }

# Waits up to 60 s until the file $1 is written again after $2; $3 is the
# journalctl selector of the process that writes it.
wait_written() {
    i=0
    while [ "$(mtime "$1")" = "$2" ]; do
        i=$((i + 1))
        if [ "$i" -gt 60 ]; then
            say "$1 was not written within 60 s" >&2
            remote "sudo -n journalctl $3 -n 40 --no-pager" >&2 || true
            exit 1
        fi
        sleep 1
    done
}

if [ -n "$ci_toml" ]; then
    say "1/5 users, state, trust"
    [ -f "$client_pem" ] || {
        say "no $client_pem; start the editor once first"
        exit 1
    }
    editor_pem=$(mktemp)
    openssl x509 -in "$client_pem" >"$editor_pem"
    upload "$editor_pem" /tmp/zh-editor.pem
    rm -f "$editor_pem"
    upload "$ci_toml" /tmp/zh-ci.toml
    remote 'sudo -n sh -s' <<EOF
set -eu
id zeughaus-ci >/dev/null 2>&1 ||
    useradd --system --home-dir $ci_home --create-home --shell /usr/sbin/nologin --user-group zeughaus-ci
loginctl enable-linger zeughaus-ci
install -d -o zeughaus-ci -g zeughaus-ci -m700 $ci_home/state $ci_home/state/clients
install -o zeughaus-ci -g zeughaus-ci -m600 /tmp/zh-ci.toml $ci_home/state/ci.toml
install -o zeughaus-ci -g zeughaus-ci -m600 /tmp/zh-editor.pem $ci_home/state/clients/hannes.pem
# bash: the daemon starts the user's terminals with its login shell. Its
# linger is the system install's, for every user zeughausd.toml maps.
id zeughaus >/dev/null 2>&1 ||
    useradd --system --home-dir $run_home --create-home --shell /bin/bash --user-group zeughaus
rm -f /tmp/zh-ci.toml /tmp/zh-editor.pem
EOF

    say "OpenBao credential"
    upload "$root/deploy/ci/openbao.sh" /tmp/zh-openbao.sh
    remote 'sudo -n sh /tmp/zh-openbao.sh; rc=$?; rm -f /tmp/zh-openbao.sh; exit $rc'
else
    say "1/5 users, OpenBao credential: kept"
fi

say "2/5 directories, storage, old binaries"
remote 'sudo -n sh -s' <<EOF
set -eu
install -d -o zeughaus-ci -g zeughaus-ci -m755 $ci_home/bin
install -d -o zeughaus -g zeughaus -m755 /var/www/zeughaus-updates
# Only a regular file is an old install; a symlink is a finished migration.
# The symlink is renamed over the old path: the rename is atomic.
old=$old_lib/bin/zeughaus-ci
if test -f "\$old" && ! test -L "\$old"; then
    install -o zeughaus-ci -g zeughaus-ci -m755 "\$old" $ci_home/bin/zeughaus-ci
    ln -sfn $ci_home/bin/zeughaus-ci "\$old.new"
    mv -f "\$old.new" "\$old"
fi
# The artifact store and the worker's blob cache live on each user's
# Storage Box sub-account (the root disk is 38 GB): <state>/ci/<name> is a
# link to <home>/storage/<name>. What a real directory held there is a cache
# and goes. While a mount is down its links dangle and the store refuses to
# open instead of filling the local disk.
command -v storagebox-mount-setup >/dev/null || {
    echo "storagebox-mount-setup is missing on sadala" >&2
    exit 1
}
# The helper refuses a sub-account it set up before ("mkdir: Already
# exists"), so a mount that is up is left alone.
sudo -u zeughaus-ci mountpoint -q $ci_home/storage ||
    storagebox-mount-setup zeughaus-ci zeughaus-ci $ci_home/storage
sudo -u zeughaus mountpoint -q $run_home/storage ||
    storagebox-mount-setup zeughaus zeughaus $run_home/storage
link_store() {
    user=\$1 home=\$2 state=\$3
    shift 3
    sudo -u \$user mountpoint -q \$home/storage
    sudo -u \$user mkdir -p \$state/ci
    for name in "\$@"; do
        sudo -u \$user mkdir -p \$home/storage/\$name
        if ! test -L \$state/ci/\$name; then
            rm -rf \$state/ci/\$name
            sudo -u \$user ln -s \$home/storage/\$name \$state/ci/\$name
        fi
    done
}
link_store zeughaus-ci $ci_home $ci_home/state blobs sets release
link_store zeughaus $run_home $worker_state blobs blob-sets
EOF

say "3/5 CI"
upload "$root/deploy/bootstrap.sh" /tmp/zh-bootstrap.sh
ci_before=$(mtime $ci_home/state/endpoint)
remote 'sudo -n sh -s' <<EOF
set -eu
cd /
sudo -u zeughaus-ci -H env XDG_RUNTIME_DIR=/run/user/\$(id -u zeughaus-ci) sh /tmp/zh-bootstrap.sh ci
EOF
wait_written $ci_home/state/endpoint "$ci_before" "_UID=\$(id -u zeughaus-ci)"
remote 'sudo -n sh -s' <<EOF
set -eu
wrapper=\$(mktemp)
printf '#!/bin/sh\nexec sudo -u zeughaus-ci $ci_home/bin/zeughaus-ci --state-dir $ci_home/state "\$@"\n' >"\$wrapper"
install -m755 "\$wrapper" /usr/local/bin/zeughaus-ci
rm -f "\$wrapper"
EOF

say "4/5 daemon"
if [ -n "$ci_toml" ]; then
    # Keys of editors that reach the user go into zeughausd.toml by hand, as
    # [[allow]] entries; the CI reaches it through [[ci]].
    remote 'sudo -n sh -s' <<EOF
set -eu
install -d -m755 $daemon_state
if ! test -e $daemon_state/zeughausd.toml; then
    config=\$(mktemp)
    printf 'alias = "sadala"\nlisten = ["10.8.0.1:7443"]\nannounce = ["10.8.0.1:7443"]\n\n[[ci]]\nurl = "%s"\nusers = ["zeughaus"]\n' \
        "\$(cat $ci_home/state/endpoint)" >"\$config"
    install -m644 "\$config" $daemon_state/zeughausd.toml
    rm -f "\$config"
fi
if ! test -e $worker_state/enlist.toml; then
    sudo -u zeughaus install -d -m700 $worker_state
    enlist=\$(mktemp)
    printf 'ci = "%s"\nblob_cache_gb = 50\n' "\$(cat $ci_home/state/endpoint)" >"\$enlist"
    install -o zeughaus -g zeughaus -m600 "\$enlist" $worker_state/enlist.toml
    rm -f "\$enlist"
fi
EOF
fi
daemon_before=$(mtime $daemon_state/local.json)
remote 'sudo -n sh -s' <<EOF
set -eu
cd /
sudo -H sh /tmp/zh-bootstrap.sh system
EOF
wait_written $daemon_state/local.json "$daemon_before" "-u zeughausd"

say "5/5 endpoints"
remote "sudo -n sh -c 'rm -rf $old_lib /tmp/zh-bootstrap.sh; printf \"ci:     %s\n\" \"\$(cat $ci_home/state/endpoint)\"; printf \"daemon: %s\n\" \"\$(cat $daemon_state/local.json)\"'"
say "done"

#!/usr/bin/env bash
# Builds the stack and starts the simulation from nothing (sim/down.sh
# first): the binaries in the toolchain image the CI builds Linux releases
# in, the machines (lib.sh), their keys from first starts, their
# configurations, and the services, until every host is parked at the CI and
# every runner enlisted.
#
# CARGO_TARGET_DIR (default target/sim) holds the build under trixie/; the
# simulation's own files go to ZH_SIM_STATE (default target/sim-state).

. "$(dirname "$0")/lib.sh"

# The toolchain image and the build, with the workspace's parent mounted so
# that sibling path dependencies are found where Cargo.toml names them.
build() {
    say "building the toolchain and machine images"
    podman build -q -t "$TOOLCHAIN" -f "$ROOT/.zeughaus-ci/trixie.Containerfile" \
        "$ROOT/.zeughaus-ci" >/dev/null
    podman build -q -t "$IMAGE" -f "$SIM_DIR/Containerfile" "$SIM_DIR" >/dev/null
    say "building the binaries into $BIN"
    local parent cargo_home
    parent=$(dirname "$ROOT")
    cargo_home=${CARGO_HOME:-$HOME/.cargo}
    mkdir -p "$TARGET/trixie" "$cargo_home/registry" "$cargo_home/git"
    podman run --rm --network=host \
        -v "$parent:$parent:ro" -v "$ROOT:$ROOT" -v "$TARGET/trixie:$TARGET/trixie" \
        -v "$cargo_home/registry:/usr/local/cargo/registry" \
        -v "$cargo_home/git:/usr/local/cargo/git" \
        -w "$ROOT" -e CARGO_TARGET_DIR="$TARGET/trixie" -e CARGO_TERM_COLOR=never \
        "$TOOLCHAIN" \
        cargo build -q -p zeughaus --features remote -p zeughausd -p zeughaus-cli -p zeughaus-ci
}

# The repository the CI builds: sim/repo committed into a bare repository
# every machine mounts at /srv/git.
make_repo() {
    local work=$STATE/repo
    rm -rf "$work" "$STATE/git"
    mkdir -p "$STATE/git"
    git init -q -b main "$work"
    cp -r "$SIM_DIR/repo/." "$work/"
    git -C "$work" add -A
    git -C "$work" -c user.name=sim -c user.email=sim@sim.invalid commit -q -m "Jobs of the simulation"
    git clone -q --bare "$work" "$STATE/git/sim.git"
}

# What home-a installs from: a release directory as the build jobs stage it
# (.zeughaus-ci/build.sh), its binaries the mounted build.
make_release() {
    local release=$STATE/release
    rm -rf "$release"
    mkdir -p "$release"
    (
        # build.sh only defines functions; its staging is the one used here.
        # shellcheck disable=SC2034
        CI_WORKSPACE=$ROOT stage=$release
        . "$ROOT/.zeughaus-ci/build.sh"
        stage_linux_share
    )
    for bin in zeughausd zeughaus-cli zeughaus; do
        ln -s "$ZH/$bin" "$release/$bin"
    done
}

# Starts machine `$1` (hostname `$2`) with the remaining podman arguments;
# every machine sees the build, the simulation's files, the repository and
# a log directory of its own.
machine() {
    local name=$1 host=$2
    shift 2
    mkdir -p "$STATE/logs/$host"
    podman run -d --name "$name" --hostname "$host" --network none \
        -v "$BIN:$ZH:ro" -v "$SIM_DIR:/opt/zh/sim:ro" -v "$STATE/git:/srv/git:ro" \
        -v "$STATE/logs/$host:/var/log/zh" \
        "$@" >/dev/null
    as_root "$name" chmod 1777 /var/log/zh
}

start_machines() {
    say "starting the machines"
    local router=(--init --cap-add NET_ADMIN --sysctl net.ipv4.ip_forward=1)
    machine "$WAN" wan "${router[@]}" "$IMAGE" sleep infinity
    machine "$HOME_GW" home-gw "${router[@]}" "$IMAGE" sleep infinity
    machine "$WORK_GW" work-gw "${router[@]}" "$IMAGE" sleep infinity
    machine "$CI" ci --init "$IMAGE" sleep infinity
    machine "$HOME_A" home-a --systemd=always -v "$STATE/release:/opt/zh/release:ro" \
        "$IMAGE" /sbin/init
    machine "$HOME_B" home-b --init "$IMAGE" sleep infinity
    machine "$WORK_A" work-a --init "$IMAGE" sleep infinity
    machine "$DESK" desk --init "$IMAGE" sleep infinity
}

# Runs `ip <args>` in the network namespace of machine `$1`, from podman's
# user namespace, which owns them all: the machines themselves need no
# right to change their network.
ip_in() {
    local pid
    pid=$(podman inspect -f '{{.State.Pid}}' "$1")
    shift
    podman unshare nsenter -t "$pid" -n ip "$@"
}

# Links interface `$2` of machine `$1`, address `$3`, to interface `$5` of
# machine `$4`, address `$6`: a netkit pair (the kernel's bridge and veth
# modules are not needed), each end routing the other's address to it.
link() {
    local pid_b
    pid_b=$(podman inspect -f '{{.State.Pid}}' "$4")
    ip_in "$1" link add "$2" type netkit peer name "$5" netns "$pid_b"
    ip_in "$1" addr add "$3/32" dev "$2"
    ip_in "$1" link set "$2" up
    ip_in "$1" route add "$6/32" dev "$2"
    ip_in "$4" addr add "$6/32" dev "$5"
    ip_in "$4" link set "$5" up
    ip_in "$4" route add "$3/32" dev "$5"
}

# A gateway lets its LAN out to the wan and the answers back in, and
# refuses every other connection from the wan.
gateway() {
    as_root "$1" sh -eu -c '
        iptables -A FORWARD -o wan -j ACCEPT
        iptables -A FORWARD -i wan -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
        iptables -A FORWARD -i wan -j REJECT
    '
}

make_links() {
    say "linking the machines"
    link "$WAN" ci 10.77.0.1 "$CI" wan "$CI_IP"
    link "$WAN" home-gw 10.77.0.1 "$HOME_GW" wan 10.77.0.3
    link "$WAN" work-gw 10.77.0.1 "$WORK_GW" wan 10.77.0.4
    link "$HOME_GW" home-a 10.77.1.1 "$HOME_A" gw "$HOME_A_IP"
    link "$HOME_GW" home-b 10.77.1.1 "$HOME_B" gw "$HOME_B_IP"
    link "$HOME_GW" desk 10.77.1.1 "$DESK" gw "$DESK_IP"
    link "$WORK_GW" work-a 10.77.2.1 "$WORK_A" gw "$WORK_A_IP"
    ip_in "$WAN" route add 10.77.1.0/24 dev home-gw
    ip_in "$WAN" route add 10.77.2.0/24 dev work-gw
    for machine in "$CI" "$HOME_GW" "$WORK_GW"; do
        ip_in "$machine" route add default dev wan
    done
    for machine in "$HOME_A" "$HOME_B" "$DESK" "$WORK_A"; do
        ip_in "$machine" route add default dev gw
    done
    gateway "$HOME_GW"
    gateway "$WORK_GW"
}

# The fingerprint of the certificate in PEM file `$2` on machine `$1`: the
# SHA-256 of its public key's DER, as weida pins it.
pem_fingerprint() {
    as_root "$1" sh -c 'openssl x509 -in "$1" -noout -pubkey | openssl pkey -pubin -outform DER |
        sha256sum | sed "s/^\([0-9a-f]*\).*/sha256:\1/"' fingerprint "$2"
}

# Starts the CI on its state directory, its log in /var/log/zh/ci.log.
start_ci() {
    as_root "$CI" sh -c "pkill -x zeughaus-ci; while pgrep -x zeughaus-ci >/dev/null; do sleep 0.1; done
        rm -f $CI_STATE/endpoint; mv -f /var/log/zh/ci.log /var/log/zh/ci.log.old 2>/dev/null; true"
    spawn_as "$CI" root sh -c \
        "exec $ZH/zeughaus-ci --state-dir $CI_STATE serve --listen $CI_IP:$CI_PORT >/var/log/zh/ci.log 2>&1"
    wait_until 30 as_root "$CI" test -s "$CI_STATE/endpoint" ||
        fail "the CI wrote no endpoint within 30 s: $(as_root "$CI" tail -5 /var/log/zh/ci.log)"
}

# Starts a daemon directly, as root or as `$2`; its log is
# /var/log/zh/zeughausd.log.
start_daemon() {
    spawn_as "$1" "${2:-root}" sh -c "exec $ZH/zeughausd serve >>/var/log/zh/zeughausd.log 2>&1"
}

# Ends every zeughausd process of a machine: the daemon and what it
# started, which a first start must not leave behind (a worker reads its
# enlist.toml once, when it starts).
stop_zeughausd() {
    as_root "$1" sh -c "pkill -f '^$ZH/zeughausd '
        while pgrep -f '^$ZH/zeughausd ' >/dev/null; do sleep 0.1; done"
}

# First starts, which make every key: the CI's (with a configuration that
# names no real host yet), each host's, and desk's client key.
make_keys() {
    say "first starts: the keys"
    put "$CI" root "$CI_STATE/ci.toml" <<EOF
# The first start only makes the CI's key; sim/up.sh writes the real file.
default_runner = "nobody"
[hosts.nobody]
fingerprint = "sha256:$(printf '0%.0s' $(seq 64))"
[runners.nobody]
host = "nobody"
user = "nobody"
EOF
    start_ci
    CI_URL=$(as_root "$CI" cat "$CI_STATE/endpoint")
    as_root "$CI" pkill -x zeughaus-ci

    # home-a's daemon becomes the system service install starts; its key
    # comes from a start of its own before that.
    start_daemon "$HOME_A"
    start_daemon "$HOME_B"
    start_daemon "$WORK_A" runner
    local local_json=/var/lib/zeughausd/local.json
    local work_json=/home/runner/.local/state/zeughaus/zeughausd/local.json
    wait_until 30 as_root "$HOME_A" test -s "$local_json" || fail "home-a wrote no local.json"
    wait_until 30 as_root "$HOME_B" test -s "$local_json" || fail "home-b wrote no local.json"
    wait_until 30 as_root "$WORK_A" test -s "$work_json" || fail "work-a wrote no local.json"
    for host in "$HOME_A" "$HOME_B" "$WORK_A"; do
        stop_zeughausd "$host"
    done
    HOME_A_FP=$(as_root "$HOME_A" jq -r .fingerprint "$local_json")
    HOME_B_FP=$(as_root "$HOME_B" jq -r .fingerprint "$local_json")
    WORK_A_FP=$(as_root "$WORK_A" jq -r .fingerprint "$work_json")
    # The fingerprints below are computed as these were.
    [ "$(pem_fingerprint "$HOME_B" /var/lib/zeughausd/host.pem)" = "$HOME_B_FP" ] ||
        fail "openssl and weida disagree on the fingerprint of home-b's key"

    # Any command that dials makes the client key.
    cli hosts >/dev/null 2>&1 || true
    DESK_PEM=/home/hannes/.local/state/zeughaus/client.pem
    as_root "$DESK" test -s "$DESK_PEM" || fail "zeughaus-cli made no client.pem on desk"
    DESK_FP=$(pem_fingerprint "$DESK" "$DESK_PEM")
    say "ci $CI_URL"
    say "home-a $HOME_A_FP, home-b $HOME_B_FP, work-a $WORK_A_FP, desk $DESK_FP"
}

# ci.toml: the three hosts, the runners (two users of home-a, one of
# work-a) and the repository; desk's key as an editor's.
configure_ci() {
    put "$CI" root "$CI_STATE/ci.toml" <<EOF
default_runner = "home-a-zeughaus"

[hosts.home-a]
fingerprint = "$HOME_A_FP"

[hosts.home-b]
fingerprint = "$HOME_B_FP"

[hosts.work-a]
fingerprint = "$WORK_A_FP"

[runners.home-a-zeughaus]
host = "home-a"
user = "zeughaus"
wait_minutes = 2

[runners.home-a-hannes]
host = "home-a"
user = "hannes"
sessions = true
wait_minutes = 2

[runners.work-a-runner]
host = "work-a"
user = "runner"
labels = ["site=work"]
wait_minutes = 2

[repos.sim]
url = "https://git.sim/sim/sim.git"
forge = "none"
default_branch = "main"
EOF
    as_root "$DESK" openssl x509 -in "$DESK_PEM" | put "$CI" root "$CI_STATE/clients/desk-hannes.pem"
}

# zeughausd.toml of a host: on machine `$1` at `$2` as `$3`, desk's key
# reaching user `$4`, the CI's users `$5`, and listening on the address `$6`
# when one is given.
host_config() {
    local machine=$1 path=$2 alias=$3 user=$4 users=$5 address=$6 owner=${7:-root}
    {
        printf 'alias = "%s"\n' "$alias"
        if [ -n "$address" ]; then
            printf 'listen = ["0.0.0.0:%s"]\nannounce = ["%s:%s"]\n' \
                "$DAEMON_PORT" "$address" "$DAEMON_PORT"
        fi
        printf '\n[[ci]]\nurl = "%s"\nusers = [%s]\n' "$CI_URL" "$users"
        printf '\n[[allow]]\nkey = "%s"\nuser = "%s"\naccess = "control"\n' "$DESK_FP" "$user"
    } | put "$machine" "$owner" "$path"
}

# enlist.toml of runner user `$2` on `$1`: the CI it enlists into, through
# the host's daemon.
enlist() {
    printf 'ci = "%s"\n' "$CI_URL" | put "$1" "$2" "/home/$2/.local/state/zeughaus/enlist.toml"
}

configure_hosts() {
    host_config "$HOME_A" /var/lib/zeughausd/zeughausd.toml home-a hannes \
        '"zeughaus", "hannes"' "$HOME_A_IP"
    host_config "$HOME_B" /var/lib/zeughausd/zeughausd.toml home-b hannes '' "$HOME_B_IP"
    host_config "$WORK_A" /home/runner/.local/state/zeughaus/zeughausd/zeughausd.toml work-a \
        runner '"runner"' '' runner
    enlist "$HOME_A" zeughaus
    enlist "$HOME_A" hannes
    enlist "$WORK_A" runner
    # The sessions' omp, through the environment of hannes's systemd manager
    # on home-a, which the shims of hannes's terminals inherit.
    echo ZEUGHAUS_OMP=/opt/zh/sim/fake-omp.sh |
        put "$HOME_A" hannes /home/hannes/.config/environment.d/zeughaus-sim.conf
    # desk's editor and command line: the CI, which lists the hosts.
    printf 'ci = ["%s"]\n' "$CI_URL" | put "$DESK" hannes /home/hannes/.local/state/zeughaus/zeughaus.toml
}

start_services() {
    say "starting the CI and the hosts"
    start_ci
    as_root "$HOME_A" "$ZH/zeughausd" install system --from /opt/zh/release ||
        fail "install system on home-a failed"
    start_daemon "$HOME_B"
    start_daemon "$WORK_A" runner
    spawn_as "$DESK" hannes sh -c \
        "exec $ZH/zeughaus --headless --control $CTL_SOCKET >/var/log/zh/editor.log 2>&1"
}

# Every runner enlisted in the CI's log since its start.
enlisted() {
    local log
    log=$(as_root "$CI" cat /var/log/zh/ci.log)
    for runner in home-a-zeughaus home-a-hannes work-a-runner; do
        grep -q "runner $runner enlisted" <<<"$log" || return 1
    done
}

main() {
    local started=$SECONDS
    "$SIM_DIR/down.sh"
    build
    make_repo
    make_release
    start_machines
    make_links
    make_keys
    configure_ci
    configure_hosts
    start_services
    say "waiting for the runners to enlist"
    wait_until 120 enlisted || fail "not every runner enlisted within 120 s; see $STATE/logs"
    wait_until 30 as_user "$DESK" hannes test -S "$CTL_SOCKET" ||
        fail "the headless editor serves no control socket; see $STATE/logs/desk/editor.log"
    say "up in $((SECONDS - started)) s"
}

main "$@"

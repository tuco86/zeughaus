# Sourced by up.sh, down.sh, run.sh and every scenario: where things are,
# what the machines are called and how a command reaches one of them.
#
# The machines are podman containers of one image (Containerfile) without a
# network of podman's: up.sh links them with netkit pairs, point to point,
# and routes between them. Nothing reaches the internet.
#
#   wan     10.77.0.1      the internet: routes between ci and the gateways
#   ci      10.77.0.2
#   home-gw 10.77.0.3      home LAN 10.77.1.0/24: home-gw .1, home-a .10,
#                          home-b .11, desk .20
#   work-gw 10.77.0.4      work LAN 10.77.2.0/24: work-gw .1, work-a .10
#
# A gateway forwards between its LAN's machines and lets every connection
# out to the wan, but refuses each new one from the wan into its LAN: what
# a home router's NAT does to them. Host state lives in $STATE (the bare
# repository, the release home-a installs from, the logs).

set -euo pipefail

SIM_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(dirname "$SIM_DIR")
# Absolute: the toolchain container mounts it at the same path.
TARGET=$(realpath -m "${CARGO_TARGET_DIR:-$ROOT/target/sim}")
# The binaries the toolchain image built, mounted into every machine.
BIN=$TARGET/trixie/debug
STATE=$(realpath -m "${ZH_SIM_STATE:-$ROOT/target/sim-state}")

IMAGE=localhost/zh-sim
TOOLCHAIN=localhost/zh-sim-toolchain

WAN=zh-wan
CI=zh-ci
HOME_GW=zh-home-gw
WORK_GW=zh-work-gw
HOME_A=zh-home-a
HOME_B=zh-home-b
WORK_A=zh-work-a
DESK=zh-desk
CONTAINERS="$WAN $CI $HOME_GW $WORK_GW $HOME_A $HOME_B $WORK_A $DESK"

CI_IP=10.77.0.2
HOME_A_IP=10.77.1.10
HOME_B_IP=10.77.1.11
WORK_A_IP=10.77.2.10
DESK_IP=10.77.1.20
CI_PORT=7450
DAEMON_PORT=7460

# Inside the machines.
ZH=/opt/zh/bin
CI_STATE=/var/lib/zeughaus-ci
CTL_SOCKET=/tmp/zh.sock

say() {
    printf '[sim] %s\n' "$*" >&2
}

# A scenario's verdict: `fail` names what differed and ends the scenario.
fail() {
    printf 'FAIL %s: %s\n' "${SCENARIO:-sim}" "$*" >&2
    exit 1
}

pass() {
    printf 'PASS %s\n' "$SCENARIO"
}

# Runs a command on a machine as root.
as_root() {
    local machine=$1
    shift
    podman exec "$machine" "$@"
}

# The podman exec options that run a command as `$1`, in the user's home
# and with the environment a login would give it.
user_options() {
    printf '%s\n' --user "$1" --workdir "/home/$1" --env "HOME=/home/$1" --env "USER=$1" \
        --env "LOGNAME=$1" --env "PATH=$ZH:/usr/local/bin:/usr/bin:/bin"
}

# Runs a command on a machine as `user`.
as_user() {
    local machine=$1 user=$2 options
    shift 2
    mapfile -t options < <(user_options "$user")
    podman exec "${options[@]}" "$machine" "$@"
}

# Starts a command on a machine as `user` (or root) and leaves it running.
spawn_as() {
    local machine=$1 user=$2 options=()
    shift 2
    if [ "$user" != root ]; then
        mapfile -t options < <(user_options "$user")
    fi
    podman exec -d "${options[@]}" "$machine" "$@" >/dev/null
}

# Writes stdin to file `$3` on a machine, as `user` (or root).
put() {
    local machine=$1 user=$2 options=()
    if [ "$user" != root ]; then
        mapfile -t options < <(user_options "$user")
    fi
    podman exec -i "${options[@]}" "$machine" sh -c 'mkdir -p "$(dirname "$1")" && cat > "$1"' put "$3"
}

# zeughaus-cli on desk, as hannes.
cli() {
    as_user "$DESK" hannes "$ZH/zeughaus-cli" "$@"
}

# The headless editor's control client on desk, against `$CTL` (the first
# editor's socket unless a scenario names another).
ctl() {
    as_user "$DESK" hannes "$ZH/zeughaus" ctl "${CTL:-$CTL_SOCKET}" "$@"
}

# zeughaus-ci on the CI's state directory.
ci() {
    as_root "$CI" "$ZH/zeughaus-ci" --state-dir "$CI_STATE" "$@"
}

# Waits up to `$1` seconds for the command after it to succeed, quietly.
wait_until() {
    local deadline=$((SECONDS + $1))
    shift
    until "$@" >/dev/null 2>&1; do
        if ((SECONDS >= deadline)); then
            return 1
        fi
        sleep 0.5
    done
}

# The newest pipeline number of the simulation's repository, 0 for none.
newest_pipeline() {
    as_root "$CI" sh -c "ls $CI_STATE/ci/pipelines/sim 2>/dev/null" |
        awk -F. '$2 == "json" && $1 > n { n = $1 } END { print n + 0 }'
}

# Queues a push of main and prints the number of the pipeline it started.
queue_pipeline() {
    local before
    before=$(newest_pipeline)
    ci run sim push main >/dev/null
    wait_until 60 pipeline_after "$before" ||
        fail "no pipeline after #$before started within 60 s"
    newest_pipeline
}

pipeline_after() {
    test "$(newest_pipeline)" -gt "$1"
}

# What `jq -r <filter>` makes of pipeline `$1`'s record.
pipeline_field() {
    as_root "$CI" jq -r "$2" "$CI_STATE/ci/pipelines/sim/$1.json"
}

# What `jq -r <filter>` makes of job `$2` of pipeline `$1`'s record; the job
# is `.` in the filter.
job_field() {
    as_root "$CI" jq -r --arg job "$2" ".jobs[] | select(.def.name == \$job) | $3" \
        "$CI_STATE/ci/pipelines/sim/$1.json"
}

# Whether job `$2` of pipeline `$1` ended, either way.
job_ended() {
    case $(job_field "$1" "$2" .status) in
        succeeded | failed | skipped) return 0 ;;
        *) return 1 ;;
    esac
}

# Whether job `$2` of pipeline `$1` is running and its runner named its
# terminal.
job_running() {
    [ "$(job_field "$1" "$2" .status)" = running ] &&
        [ "$(job_field "$1" "$2" '.terminal[2] // empty')" != "" ]
}

# Whether terminal `$3` of host `$1` (desk's user there, or `--user $2`
# unless `$2` is -) shows a line that is `$4` alone, among its last 200
# rows and its screen.
dump_shows() {
    local user=() screen
    if [ "$2" != - ]; then
        user=(--user "$2")
    fi
    screen=$(cli term dump --host "$1" "${user[@]}" "$3" --rows 200) || return 1
    grep -qxE "$4 *" <<<"$screen"
}

# The text a tool of desk's `zeughaus-cli mcp` answers: tool `$1` with the
# JSON arguments `$2`.
mcp_tool() {
    local options
    mapfile -t options < <(user_options hannes)
    printf '%s\n' \
        '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sim","version":"1"}}}' \
        '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}" |
        podman exec -i "${options[@]}" "$DESK" sh -c \
            "$ZH/zeughaus-cli mcp 2>/dev/null | jq -r 'select(.id == 2) | .result.content[0].text // .error.message'"
}

# Whether a shim of terminal `$2` runs on machine `$1`.
shim_runs() {
    as_root "$1" pgrep -f "zeughausd shim --terminal $2 " >/dev/null
}

shim_gone() {
    ! shim_runs "$@"
}

# `jq -r <filter>` of stdin, run on the CI machine: the host needs no jq.
json() {
    podman exec -i "$CI" jq -r "$@"
}

# topology: desk lists every host with the route it takes there: the two
# hosts of its LAN directly at the address each announced, work-a, which
# nothing reaches behind work-gw, through the CI it is parked at.
. "$(dirname "$0")/../lib.sh"

hosts=$(cli host list) || fail "zh host list failed"
route_of() {
    grep "^$1 " <<<"$hosts" || fail "host list lists no $1:
$hosts"
}
home_a=$(route_of home-a)
home_b=$(route_of home-b)
work_a=$(route_of work-a)
[[ $home_a == *" direct $HOME_A_IP:$DAEMON_PORT" ]] || fail "home-a: $home_a"
[[ $home_b == *" direct $HOME_B_IP:$DAEMON_PORT" ]] || fail "home-b: $home_b"
[[ $work_a == *" ci weida://sha256:"*"@$CI_IP:$CI_PORT"* ]] || fail "work-a: $work_a"
pass

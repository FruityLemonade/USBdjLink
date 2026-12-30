#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Check that the tempo master role passes between two 850s and a LAN player.
#
# Linux, as root. Two network namespaces joined by a virtual cable stand for
# the bridge's computer and a player. The bridge's network side, prolink's
# player and every packet between them are real; the 850s' reports are made up
# in src/lan.rs, so no emulator is needed. Pass --serve to have the bridge's
# own player on the network too.
set -eu
cd "$(dirname "$0")/.."
[ "${1:-}" = --serve ] && export CHECK_SERVE=1

cargo build --locked --example lan_deck
test=$(cargo test --locked --no-run 2>&1 | sed -n 's/.*unittests src\/main.rs (\(.*\)).*/\1/p')

a=usbdj-a-$$ b=usbdj-b-$$ log=$(mktemp)
player=
cleanup() {
    [ -z "$player" ] || kill "$player" 2>/dev/null || true
    ip netns del "$a" 2>/dev/null || true
    ip netns del "$b" 2>/dev/null || true
    rm -f "$log"
}
trap cleanup EXIT
ip netns add "$a"
ip netns add "$b"
ip -n "$a" link add lan0 type veth peer name lan0 netns "$b"
for address in 5 2 3; do ip -n "$a" addr add "10.77.0.$address/24" brd + dev lan0; done
ip -n "$b" addr add 10.77.0.9/24 brd + dev lan0
for ns in "$a" "$b"; do ip -n "$ns" link set lo up; ip -n "$ns" link set lan0 up; done

ip netns exec "$b" target/debug/examples/lan_deck lan0 >"$log" 2>&1 &
player=$!
status=0
CHECK_INTERFACE=lan0 CHECK_ADDRESSES=10.77.0.2,10.77.0.3 ip netns exec "$a" \
    "$test" --ignored --nocapture the_master_role_goes_round_a_real_network || status=$?
[ "$status" = 0 ] || kill "$player" 2>/dev/null || true
wait "$player" || status=$?
player=
cat "$log"
[ "$status" = 0 ] && echo "PASS the master role passes both ways"
exit "$status"

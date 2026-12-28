#!/bin/sh
# Read-only bandwidth report. No configuration edits, service restarts or dependencies.
set -eu
seconds="${1:-125}"
case "$seconds" in ''|*[!0-9]*) echo "Usage: $0 [seconds, default 125] [admin endpoint]" >&2; exit 1;; esac
[ "$seconds" -gt 0 ] || exit 1
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT HUP INT TERM
ep="${2:-}"
if [ -z "$ep" ] && command -v yggdrasilctl >/dev/null 2>&1; then
    for candidate in unix:///tmp/yggdrasil/ygg0.sock unix:///var/run/yggdrasil.sock unix:///run/yggdrasil.sock tcp://127.0.0.1:9001; do
        if yggdrasilctl -endpoint="$candidate" getSelf >/dev/null 2>&1; then ep="$candidate"; break; fi
    done
fi
snapshot() {
    for f in /sys/class/net/*; do
        iface=${f##*/}
        [ "$iface" != lo ] || continue
        [ -r "$f/statistics/rx_bytes" ] && [ -r "$f/statistics/tx_bytes" ] || continue
        printf '%s %s %s\n' "$iface" "$(cat "$f/statistics/rx_bytes")" "$(cat "$f/statistics/tx_bytes")"
    done
}
report() {
    echo "=== $1: $(date -u) ==="
    if [ -r /tmp/belka-traffic.json ]; then
        printf 'Belka TCP listener: '; cat /tmp/belka-traffic.json; echo
    else
        echo "Belka TCP listener: meter not available (install new version first)"
    fi
    if [ -n "$ep" ]; then
        echo "Yggdrasil peers (may contain peer addresses; redact if sharing):"
        yggdrasilctl -endpoint="$ep" getPeers || true
    fi
}
start=$(date +%s)
snapshot > "$scratch/first"
report BEFORE
sleep "$seconds"
snapshot > "$scratch/second"
end=$(date +%s)
report AFTER
echo "=== Interface delta, bytes and average TX Mbit/s ==="
awk -v secs="$((end-start))" 'NR==FNR{rx[$1]=$2;tx[$1]=$3;next} $1 in tx{if($2>=rx[$1] && $3>=tx[$1])printf "%-16s RX %.0f TX %.0f TX %.3f Mbit/s\n",$1,$2-rx[$1],$3-tx[$1],8*($3-tx[$1])/(secs*1000000);else print $1,"counter reset"}' "$scratch/first" "$scratch/second"
echo "Compare ygg peer deltas, physical WAN interface, ygg0, and Belka ygg_tx. Do not sum virtual and physical interfaces."

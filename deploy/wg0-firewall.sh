#!/usr/bin/env bash
# wg0-firewall.sh — keep the control, PWA and app ports on the WireGuard
# interface only.
#
# Of the tunnel's TCP surface, 8080 (CA cert) and 8443 (HTTPS+PWA+/ws) are
# bound to the wg address, so they are not reachable off wg0; 9443 (control)
# binds loopback only, so it is unreachable off-host regardless; 8600-8799
# (the app ports, one per opened app) are bound to the wg address by a relay
# that also refuses peers outside the tunnel subnet. This adds an explicit
# drop as belt-and-braces defense in depth for all of them: accept those ports
# only on wg0 (and lo), drop them on every other input interface, and leave
# everything else — including 51820/udp — untouched. Idempotent (re-runnable).
#
# The drop is host-wide, not tunel-scoped: it matches those destination ports
# on every non-wg0, non-lo input interface regardless of which process is
# listening, so any UNRELATED service on this host using 8080, 8443, 9443 or
# any port in 8600-8799 also becomes unreachable from the LAN once this
# ruleset is loaded.
#
# Env: WG_IFACE (default wg0), DRY_RUN (when set, print intent and exit),
# DUMP_RULESET (when set, print the nft ruleset that would be applied and
# exit, without invoking nft).
set -euo pipefail

WG_IFACE="${WG_IFACE:-wg0}"

if [ -n "${DRY_RUN:-}" ]; then
    echo "DRY_RUN: would restrict tcp dport 8080,8443,9443,8600-8799 to $WG_IFACE (and lo), drop elsewhere, host-wide"
    exit 0
fi

RULESET="$(cat <<EOF
table inet tunel {
    chain input {
        type filter hook input priority 0; policy accept;
        iifname "lo" accept
        iifname "$WG_IFACE" tcp dport { 8080, 8443, 9443, 8600-8799 } accept
        tcp dport { 8080, 8443, 9443, 8600-8799 } drop
    }
}
EOF
)"

if [ -n "${DUMP_RULESET:-}" ]; then
    printf '%s\n' "$RULESET"
    exit 0
fi

if ! command -v nft >/dev/null 2>&1; then
    echo "error: nft (nftables) is required" >&2
    exit 1
fi

# Load as a single atomic transaction: `add table` + `flush table` recreates
# the table's contents idempotently (creating it if absent, replacing it
# wholesale if present) in one `nft -f -` call, so there is no window where
# the host runs without these rules.
printf 'add table inet tunel\nflush table inet tunel\n%s\n' "$RULESET" | nft -f -
echo "wg0-firewall: restricted 8080/8443/9443/8600-8799 to $WG_IFACE, dropped on every other interface host-wide"

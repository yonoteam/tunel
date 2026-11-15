#!/usr/bin/env bash
# smoke-root.sh — exercise the paths the hermetic test suite cannot reach.
#
# `cargo test` covers wg-enroll's allocation logic and its --dry-run output, and
# asserts the firewall ruleset structurally. None of it can touch the things
# that exist only with root:
#
#   * the non-dry-run wg-enroll path — the wg0.conf append, the `wg set` that
#     programs the interface, and the rollback that must undo the append when
#     `wg set` fails or cannot be spawned at all;
#   * the firewall ruleset actually loading — `nft --check` needs a netlink
#     socket, so an unprivileged run cannot even parse-check it;
#   * whether tunel-wg-helper's shipped CapabilityBoundingSet is enough to
#     create its socket in a directory another account owns at 0710. A
#     bounding set is only applied by a manager, and scripts/check-units.mjs
#     can assert that the line still reads the way its comment claims but
#     never that the kernel agrees the set is sufficient.
#
# Cases 1-6 run inside a throwaway network namespace, so the host's interfaces,
# routes and nftables ruleset are never touched. The namespace is deleted on
# exit, including on failure. Case 7 needs no namespace and touches no
# interface: it works in the same scratch directory, under an id no account on
# the box holds, and rides in this script only because it needs root.
#
# Usage (from the repo root, after an unprivileged build):
#
#     cargo build --release -p tunneld
#     DRY_RUN=1 PREFIX=/tmp/tunel-smoke-cfg HOST=10.7.0.1 \
#       WG_ENDPOINT=vpn.example.com:51820 \
#       TUNNELD_BIN=$PWD/target/release/tunneld SKIP_PWA_BUILD=1 ./install.sh
#     sudo TUNNELD_BIN=$PWD/target/release/tunneld \
#          CONFIG=/tmp/tunel-smoke-cfg/tunneld.toml ./smoke-root.sh
#
# Env: TUNNELD_BIN (required), CONFIG (required, a rendered tunneld.toml),
#      NS (namespace name, default tunel-smoke).
set -euo pipefail

NS="${NS:-tunel-smoke}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FAILURES=0
CHECKS=0

pass() { CHECKS=$((CHECKS + 1)); echo "  ok   $1"; }
fail() { CHECKS=$((CHECKS + 1)); FAILURES=$((FAILURES + 1)); echo "  FAIL $1"; }
check() { # check <description> <haystack> <needle>
    if printf '%s' "$2" | grep -qF -- "$3"; then pass "$1"; else
        fail "$1"
        echo "       expected to find: $3"
        echo "       in: $2" | head -20
    fi
}
refute() { # refute <description> <haystack> <needle>
    if printf '%s' "$2" | grep -qF -- "$3"; then
        fail "$1"
        echo "       did not expect: $3"
    else pass "$1"; fi
}

[ "$(id -u)" -eq 0 ] || { echo "error: must run as root (needs netns + wg + nft)" >&2; exit 1; }
: "${TUNNELD_BIN:?set TUNNELD_BIN to a built tunneld binary}"
: "${CONFIG:?set CONFIG to a rendered tunneld.toml}"
[ -x "$TUNNELD_BIN" ] || { echo "error: $TUNNELD_BIN is not executable" >&2; exit 1; }
[ -r "$CONFIG" ] || { echo "error: $CONFIG is not readable" >&2; exit 1; }
# systemd-run and getent are case 7's: it applies a capability bounding set the
# way the unit does, and it needs an id no account on this box holds.
for t in ip wg nft systemd-run getent; do
    command -v "$t" >/dev/null 2>&1 || { echo "error: $t is required" >&2; exit 1; }
done

SCRATCH="$(mktemp -d)"
cleanup() {
    ip netns pids "$NS" >/dev/null 2>&1 && ip netns del "$NS" >/dev/null 2>&1 || true
    rm -rf "$SCRATCH"
}
trap cleanup EXIT
ip netns del "$NS" >/dev/null 2>&1 || true

echo "== setting up an isolated namespace ($NS) with a live wg0"
ip netns add "$NS"
ip netns exec "$NS" ip link set lo up
ip netns exec "$NS" ip link add wg0 type wireguard
SERVER_KEY="$SCRATCH/server.key"
(umask 077; wg genkey > "$SERVER_KEY")
ip netns exec "$NS" wg set wg0 private-key "$SERVER_KEY" listen-port 51820
ip netns exec "$NS" ip addr add 10.7.0.1/24 dev wg0
ip netns exec "$NS" ip link set wg0 up
ip netns exec "$NS" wg show wg0 >/dev/null

WG_CONF="$SCRATCH/wg0.conf"
cat > "$WG_CONF" <<EOF
[Interface]
PrivateKey = $(cat "$SERVER_KEY")
Address = 10.7.0.1/24
ListenPort = 51820
EOF
chmod 600 "$WG_CONF"

enroll() { # enroll <conf> <label> -> writes $SCRATCH/out, $SCRATCH/err, returns exit code
    set +e
    ip netns exec "$NS" "$TUNNELD_BIN" wg-enroll \
        --config "$CONFIG" --wg-conf "$1" --label "$2" \
        > "$SCRATCH/out" 2> "$SCRATCH/err"
    local rc=$?
    set -e
    return $rc
}

echo
echo "== 1. a real enrollment programs both the file and the live interface"
enroll "$WG_CONF" smoke-a || { echo "  FAIL enroll exited $?"; cat "$SCRATCH/err"; FAILURES=$((FAILURES + 1)); }
OUT="$(cat "$SCRATCH/out")"; ERR="$(cat "$SCRATCH/err")"
check "reports the assigned address" "$ERR" "enrolled smoke-a as 10.7.0.2 on wg0"
check "client config carries the address" "$OUT" "Address = 10.7.0.2/32"
check "client config carries the endpoint" "$OUT" "Endpoint ="
check "peer block appended to wg0.conf" "$(cat "$WG_CONF")" "AllowedIPs = 10.7.0.2/32"
check "peer block is labelled" "$(cat "$WG_CONF")" "# smoke-a"
PUB_A="$(grep -A2 '# smoke-a' "$WG_CONF" | sed -n 's/^PublicKey = //p')"
LIVE="$(ip netns exec "$NS" wg show wg0)"
check "peer is live on the interface" "$LIVE" "$PUB_A"
check "live peer holds the allowed-ip" "$LIVE" "10.7.0.2/32"

echo
echo "== 2. a second enrollment allocates the next address against the real file"
enroll "$WG_CONF" smoke-b || { echo "  FAIL enroll exited $?"; cat "$SCRATCH/err"; FAILURES=$((FAILURES + 1)); }
check "second device gets .3" "$(cat "$SCRATCH/err")" "enrolled smoke-b as 10.7.0.3 on wg0"
check "both peers on the interface" "$(ip netns exec "$NS" wg show wg0)" "10.7.0.3/32"

echo
echo "== 3. a failing \`wg set\` rolls the append back"
# The interface name comes from the conf's file stem, so a conf named after an
# interface that does not exist makes the real `wg set` fail.
ABSENT="$SCRATCH/wgabsent.conf"
cp "$WG_CONF" "$ABSENT"
BEFORE="$(sha256sum < "$ABSENT")"
if enroll "$ABSENT" smoke-c; then
    fail "enroll against a missing interface should have failed"
else
    pass "enroll against a missing interface exits non-zero"
fi
check "explains the rollback" "$(cat "$SCRATCH/err")" "rolled back the appended peer block"
if [ "$(sha256sum < "$ABSENT")" = "$BEFORE" ]; then
    pass "wg0.conf is byte-identical after the rollback"
else
    fail "wg0.conf was left modified after a failed \`wg set\`"
    diff <(echo "$BEFORE") <(sha256sum < "$ABSENT") || true
fi
refute "no orphaned address was burned" "$(cat "$ABSENT")" "10.7.0.4"

echo
echo "== 4. a conf with no [Interface] section is refused, not appended to"
HEADLESS="$SCRATCH/wg0-headless.conf"
printf '# no interface section here\n' > "$HEADLESS"
BEFORE="$(sha256sum < "$HEADLESS")"
if enroll "$HEADLESS" smoke-d; then
    fail "enroll into a conf without [Interface] should have failed"
else
    pass "enroll into a conf without [Interface] exits non-zero"
fi
check "explains what is missing" "$(cat "$SCRATCH/err")" "has no [Interface] section"
if [ "$(sha256sum < "$HEADLESS")" = "$BEFORE" ]; then
    pass "the conf is untouched"
else
    fail "the conf was modified despite the refusal"
fi

echo
echo "== 5. the firewall ruleset actually loads"
set +e
FW_OUT="$(ip netns exec "$NS" env WG_IFACE=wg0 bash "$SCRIPT_DIR/deploy/wg0-firewall.sh" 2>&1)"
FW_RC=$?
set -e
if [ $FW_RC -eq 0 ]; then pass "wg0-firewall.sh applied cleanly"; else
    fail "wg0-firewall.sh exited $FW_RC"
    echo "$FW_OUT"
fi
RULESET="$(ip netns exec "$NS" nft list table inet tunel 2>&1)"
check "table exists in the kernel" "$RULESET" "table inet tunel"
check "input hook registered" "$RULESET" "type filter hook input"
check "accepts on wg0" "$RULESET" "iifname \"wg0\""
check "drops the control ports elsewhere" "$RULESET" "drop"
refute "the wg port itself is untouched" "$RULESET" "51820"
# The accept must precede the drop, or the ports are blocked on wg0 too.
if [ "$(printf '%s' "$RULESET" | grep -n 'iifname "wg0"' | head -1 | cut -d: -f1)" \
   -lt "$(printf '%s' "$RULESET" | grep -n 'drop' | head -1 | cut -d: -f1)" ]; then
    pass "the wg0 accept precedes the drop"
else
    fail "rule order is wrong: the drop precedes the wg0 accept"
fi

echo
echo "== 6. re-applying the firewall is idempotent"
ip netns exec "$NS" env WG_IFACE=wg0 bash "$SCRIPT_DIR/deploy/wg0-firewall.sh" >/dev/null
AGAIN="$(ip netns exec "$NS" nft list table inet tunel)"
if [ "$(printf '%s' "$AGAIN" | grep -c 'dport')" = "$(printf '%s' "$RULESET" | grep -c 'dport')" ]; then
    pass "re-running does not duplicate rules"
else
    fail "re-running duplicated rules"
    printf '%s\n' "$AGAIN"
fi

echo
echo "== 7. the helper's capability set is enough to bind its socket, and no less"
# The helper's socket is created inside /etc/tunel/state, a directory owned by
# `tunneld` at mode 0710 - root is neither its owner nor in its group, and the
# other bits are empty, so every access there is a capability question that the
# ordinary permission bits do not answer. That is how this unit came to ship
# with `CAP_DAC_READ_SEARCH` and fail on every start of its first real install:
# read and traverse, never write.
#
# The directory here is owned by a throwaway uid AND gid rather than by
# `tunneld`, which a box that has never run install.sh does not have. No
# account is created for it: chown takes numeric ids whether or not a passwd
# entry exists, which is the point.
#
# The set is READ OUT OF THE UNIT FILE, never copied. A copy would go on
# passing against exactly the set that shipped broken, which is the whole
# failure this case exists to catch.
HELPER_UNIT="$SCRIPT_DIR/deploy/tunel-wg-helper.service"
UNIT_CAPS="$(sed -n 's/^CapabilityBoundingSet=[[:space:]]*//p' "$HELPER_UNIT" 2>/dev/null || true)"
THROWAWAY=""
if [ "$(printf '%s\n' "$UNIT_CAPS" | grep -c '[^[:space:]]')" != 1 ]; then
    fail "deploy/tunel-wg-helper.service names exactly one CapabilityBoundingSet"
    echo "       read: ${UNIT_CAPS:-<nothing>}"
    echo "       the rest of this case is skipped: there is no set to run under, and"
    echo "       hard-coding one here is the copy this case exists to avoid."
else
    pass "read the bounding set out of the unit file: $UNIT_CAPS"
    for candidate in $(seq 60999 -1 60900); do
        if ! getent passwd "$candidate" >/dev/null 2>&1 &&
           ! getent group "$candidate" >/dev/null 2>&1; then
            THROWAWAY="$candidate"
            break
        fi
    done
    [ -n "$THROWAWAY" ] || fail "no free uid/gid in 60900-60999 to own the test directory"
fi

if [ -n "$THROWAWAY" ]; then
    CAPDIR="$SCRATCH/state-0710"
    mkdir -p "$CAPDIR"
    chown "$THROWAWAY:$THROWAWAY" "$CAPDIR"
    chmod 0710 "$CAPDIR"
    PROBE_SOCK="$CAPDIR/wg-helper.sock"
    ls -ld "$CAPDIR"

    # `systemd-run` is what applies a bounding set the same way the unit does.
    # --pipe so the child's own error text is what gets read rather than a
    # summary; only the bounding set is set, because for a process already
    # running as uid 0 that set is the whole of the restriction.
    RUN_OUT=""
    RUN_RC=0
    run_under() { # run_under <caps> <cmd...>
        local caps="$1"
        shift
        set +e
        RUN_OUT="$(systemd-run --quiet --wait --pipe --collect \
            --property="CapabilityBoundingSet=$caps" --uid=0 -- "$@" 2>&1)"
        RUN_RC=$?
        set -e
    }

    echo "-- the two syscalls bind_socket makes there, under the shipped set"
    run_under "$UNIT_CAPS" touch "$PROBE_SOCK"
    if [ "$RUN_RC" -eq 0 ] && [ -e "$PROBE_SOCK" ]; then
        pass "creating the socket file succeeds under the unit's own set"
    else
        fail "creating the socket file was refused under the unit's own set"
        echo "       set: $UNIT_CAPS"
        echo "       $RUN_OUT"
    fi

    run_under "$UNIT_CAPS" chgrp "$THROWAWAY" "$PROBE_SOCK"
    if [ "$RUN_RC" -eq 0 ]; then
        pass "handing the socket to the directory's group succeeds under it too"
    else
        fail "the chgrp was refused under the unit's own set"
        echo "       $RUN_OUT"
    fi

    # The negative control. Without it a full-cap root passes everything above
    # while proving nothing about the line: every check so far would pass just
    # as well on a machine where the bounding set was never applied at all.
    echo "-- the same two syscalls under the set that shipped broken"
    rm -f "$PROBE_SOCK"
    run_under "CAP_NET_ADMIN CAP_DAC_READ_SEARCH" touch "$PROBE_SOCK"
    if [ "$RUN_RC" -eq 0 ]; then
        fail "CAP_DAC_READ_SEARCH created the socket file, so the set is not being applied"
    else
        pass "creating the socket file is refused under CAP_DAC_READ_SEARCH"
    fi
    # The kernel's own word, not merely a non-zero exit: a refusal for some
    # other reason - a systemd-run that would not start, a path typo - is a
    # pass this control must not give.
    check "and refused with EACCES" "$RUN_OUT" "Permission denied"
    refute "nothing was created" "$(ls -A "$CAPDIR")" "wg-helper.sock"

    # The chgrp needs a file to act on, so it is placed by the outer full-cap
    # root: what is under test is the capability, not the file's absence.
    touch "$PROBE_SOCK"
    run_under "CAP_NET_ADMIN CAP_DAC_READ_SEARCH" chgrp "$THROWAWAY" "$PROBE_SOCK"
    if [ "$RUN_RC" -eq 0 ]; then
        fail "the chgrp succeeded without CAP_CHOWN, so the set is not being applied"
    else
        pass "handing the socket to another group is refused without CAP_CHOWN"
    fi
    check "and refused with EPERM" "$RUN_OUT" "Operation not permitted"
fi

echo
if [ "$FAILURES" -eq 0 ]; then
    echo "PASS — $CHECKS checks, 0 failures"
else
    echo "FAIL — $CHECKS checks, $FAILURES failures"
fi
exit "$((FAILURES > 0))"

#!/usr/bin/env bash
# Installs tunel-wg-helper: the root process that removes one WireGuard peer.
#
#   cargo build --release
#   sudo scripts/install-wg-helper.sh
#
# Non-destructive and idempotent: re-running installs the current binary and
# restarts the unit. It never edits tunneld.toml and never touches wg0.conf.
#
# Run by install.sh on a full install, and on its own to upgrade the helper.
# NOT run by update-deploy.sh, and NOT in the deploy
# bundle's allowlist (crates/tunel-updated/src/bundle.rs permits bin/tunneld,
# bin/tunel-cp, bin/tunel-resident, pwa/ and meta.json). The same rule the
# updater follows, for the same reason: a bad build of a root component must
# not be able to ship itself.
set -euo pipefail

PREFIX="${PREFIX:-/etc/tunel}"
BIN_DIR="${BIN_DIR:-/usr/local/bin}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="${SRC:-$SCRIPT_DIR/target/release/tunel-wg-helper}"
IFACE="${IFACE:-wg0}"
WG_CONF="${WG_CONF:-/etc/wireguard/$IFACE.conf}"
SOCKET="$PREFIX/state/wg-helper.sock"
UNIT=/etc/systemd/system/tunel-wg-helper.service

[ "$(id -u)" = 0 ] || { echo "!! run as root" >&2; exit 1; }
[ -x "$SRC" ] || { echo "!! no built binary at $SRC -- run: cargo build --release" >&2; exit 1; }
[ -f "$PREFIX/tunneld.toml" ] || { echo "!! no $PREFIX/tunneld.toml -- install tunneld first" >&2; exit 1; }
getent group tunneld >/dev/null || { echo "!! group tunneld does not exist -- install tunneld first" >&2; exit 1; }

echo "-- installing $SRC -> $BIN_DIR/tunel-wg-helper"
install -m 0755 -o root -g root "$SRC" "$BIN_DIR/tunel-wg-helper"

echo "-- rendering $UNIT"
sed \
    -e "s#/etc/tunel/state/wg-helper.sock#$SOCKET#g" \
    -e "s#/etc/tunel/tunneld.toml#$PREFIX/tunneld.toml#g" \
    -e "s#/etc/tunel/state#$PREFIX/state#g" \
    "$SCRIPT_DIR/deploy/tunel-wg-helper.service" > "$UNIT"
chmod 0644 "$UNIT"

echo "-- systemctl daemon-reload"
systemctl daemon-reload
echo "-- systemctl enable --now tunel-wg-helper"
systemctl enable --now tunel-wg-helper >/dev/null
systemctl restart tunel-wg-helper

for _ in $(seq 1 50); do
    [ -S "$SOCKET" ] && break
    sleep 0.1
done

echo
echo "-- unit state"
systemctl is-active tunel-wg-helper || { echo "!! not active"; journalctl -u tunel-wg-helper -n 30 --no-pager; exit 1; }

echo
echo "-- socket (expect srw-rw---- root tunneld)"
ls -l "$SOCKET" 2>&1 || { echo "!! socket missing"; exit 1; }

# Two probes, and each answers a question the other cannot.
#
# 1. Garbage gets `bad-signature` back. That proves the binary just installed
#    is the process answering on this socket -- an `is-active` says only that
#    something with that unit name is running, which an older build satisfies
#    perfectly.
echo
echo "-- probe: a garbage request must be refused"
reply="$(printf '{"not":"a request"}\n' | timeout 5 socat - "UNIX-CONNECT:$SOCKET" 2>/dev/null || true)"
case "$reply" in
    *bad-signature*) echo "   ok: $reply" ;;
    "") echo "!! no reply -- is socat installed? try: printf '{}\\n' | nc -U $SOCKET"; exit 1 ;;
    *) echo "!! unexpected reply: $reply"; exit 1 ;;
esac

# 2. An address nothing holds gets `unknown-address`. This is the one probe
#    that proves the *hardening* works: reaching that answer means `wg show`
#    actually ran under CapabilityBoundingSet, RestrictAddressFamilies and
#    ProtectSystem=strict. The unit file is reasoned rather than measured, and
#    this is the measurement. It needs a real signature, so it is only run
#    when a device is enrolled -- with no devices there is nothing to sign as,
#    and the request would stop at the enrolment check before reaching `wg`.
echo
echo "-- probe: wg show must run under this unit's hardening"
echo "   (skipped: needs an enrolled device's key to sign with. Run a real"
echo "    revoke from the phone against a device whose peer is already gone;"
echo "    the reply must be unknown-address, not wg-failed. wg-failed here"
echo "    means the hardening is blocking wg, not that the peer is missing.)"

echo
echo "-- done. The helper is NOT in the deploy bundle allowlist: a phone deploy"
echo "   cannot update it. Re-run this script after building a new release."

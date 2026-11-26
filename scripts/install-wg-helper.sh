#!/usr/bin/env bash
# Installs tunel-wg-helper: the root process that removes one WireGuard peer.
#
#   cargo build --release
#   sudo scripts/install-wg-helper.sh
#
# Non-destructive and idempotent: re-running installs the current binary and
# restarts the unit. It never edits tunneld.toml and never touches wg0.conf.
#
# Called by install.sh, or separately to upgrade the helper. Neither
# update-deploy.sh nor a phone bundle installs it. The allowlist in
# crates/tunel-updated/src/bundle.rs excludes both root components to prevent
# phone-approved deployments from replacing either root component.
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

# The unsigned probe checks request rejection. The signed probe below checks
# whether `wg` can run under the unit's hardening.
# After the restart, a `bad-signature` reply confirms request rejection on
# this socket, without requiring an enrolled device's key.
# Neither that reply nor `is-active` identifies which build is running.
echo
echo "-- probe: a garbage request must be refused"
reply="$(printf '{"not":"a request"}\n' | timeout 5 socat - "UNIX-CONNECT:$SOCKET" 2>/dev/null || true)"
case "$reply" in
    *bad-signature*) echo "   ok: $reply" ;;
    "") echo "!! no reply -- is socat installed? try: printf '{}\\n' | nc -U $SOCKET"; exit 1 ;;
    *) echo "!! unexpected reply: $reply"; exit 1 ;;
esac

# A signed request for an absent address should return `unknown-address`,
# proving `wg show` ran under CapabilityBoundingSet, RestrictAddressFamilies
# and ProtectSystem=strict. This script skips that probe because it needs
# an enrolled device's signing key. An unsigned request cannot reach `wg`.
echo
echo "-- probe: wg show must run under this unit's hardening"
echo "   (skipped: needs an enrolled device's key to sign with. Run a real"
echo "    revoke from the phone against a device whose peer is already gone;"
echo "    the reply must be unknown-address, not wg-failed. wg-failed here"
echo "    means the hardening is blocking wg, not that the peer is missing.)"

echo
echo "-- done. The helper is NOT in the deploy bundle allowlist: a phone deploy"
echo "   cannot update it. Re-run this script after building a new release."

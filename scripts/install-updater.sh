#!/usr/bin/env bash
# Install or replace the updater on an already provisioned server.
#
# The provisioning script install.sh installs this daemon and preserves server
# identity unless REPROVISION is set. The script update-deploy.sh and phone
# bundles leave tunel-updated unchanged. This script installs the updater and
# enables its card socket.
#
# Run as root. Idempotent: re-running installs the current binary and leaves an
# already-correct config untouched.
#
#   sudo scripts/install-updater.sh
#
# The updater needs the operator's non-root account to restart tunel-cp in
# that account's user manager. Set OPERATOR or inherit SUDO_USER:
#
#   sudo OPERATOR=alice scripts/install-updater.sh
#
# The daemon enables the cp.sock peer check unless tunneld.toml sets
# `cp_peer_check = false`. Run scripts/preflight-cp-peer-check.sh before
# deploying a build that enforces the check. No config write is needed here.
set -euo pipefail

PREFIX="${PREFIX:-/etc/tunel}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="$REPO/target/release/tunel-updated"
UNIT_SRC="$REPO/deploy/tunel-updated.service"
TOML="$PREFIX/tunneld.toml"

[ "$(id -u)" -eq 0 ] || { echo "error: must run as root" >&2; exit 1; }
[ -x "$BIN_SRC" ]    || { echo "error: no built binary at $BIN_SRC — run: cargo build --release -p tunel-updated" >&2; exit 1; }
[ -f "$UNIT_SRC" ]   || { echo "error: no unit template at $UNIT_SRC" >&2; exit 1; }
[ -f "$TOML" ]       || { echo "error: $TOML not found — this server is not provisioned; use install.sh" >&2; exit 1; }

OPERATOR="${OPERATOR:-${SUDO_USER:-}}"
[ -n "$OPERATOR" ] || { echo "error: OPERATOR is not set and \$SUDO_USER is empty — run: sudo OPERATOR=<account> $0" >&2; exit 1; }
[ "$OPERATOR" != "root" ] || { echo "error: OPERATOR must not be root: it is the account that runs tunel-cp" >&2; exit 1; }
printf '%s' "$OPERATOR" | grep -Eq '^[A-Za-z0-9._][A-Za-z0-9._-]{0,31}$' || { echo "error: OPERATOR=$OPERATOR is not a valid account name" >&2; exit 1; }
# Require --operator support to avoid restarting another account's manager.
"$BIN_SRC" run --help 2>&1 | grep -q -- '--operator' || { echo "error: $BIN_SRC does not accept --operator — rebuild it: cargo build --release -p tunel-updated" >&2; exit 1; }

echo "-- installing binary to /usr/local/bin/tunel-updated"
install -m 0755 -o root -g root "$BIN_SRC" /usr/local/bin/tunel-updated

echo "-- rendering $PREFIX/tunel-updated.service"
sed -e "s|__PREFIX__|$PREFIX|g" -e "s|__OPERATOR__|$OPERATOR|g" "$UNIT_SRC" > "$PREFIX/tunel-updated.service"
if grep -q '__[A-Z_]*__' "$PREFIX/tunel-updated.service"; then
    echo "error: $PREFIX/tunel-updated.service still has an unsubstituted placeholder" >&2
    exit 1
fi
chmod 0644 "$PREFIX/tunel-updated.service"

echo "-- installing /etc/systemd/system/tunel-updated.service"
install -m 0644 -o root -g root "$PREFIX/tunel-updated.service" /etc/systemd/system/tunel-updated.service

# TOML keys after [wg] belong to that table. Appending a top-level key would
# make Config fail to load. Prefer insertion before the WireGuard banner to
# keep the key outside that heading, falling back to the [wg] header.
insert_top_level() {
    local file="$1" line="$2"
    if grep -qE '^# --- WireGuard params' "$file"; then
        awk -v ins="$line" '/^# --- WireGuard params/ && !done { print ins; print ""; done=1 } { print }' "$file" > "$file.tmp"
    else
        awk -v ins="$line" '/^\[wg\]/ && !done { print ins; print ""; done=1 } { print }' "$file" > "$file.tmp"
    fi
    mv "$file.tmp" "$file"
}

BACKUP="$TOML.bak.$(date +%Y%m%d-%H%M%S)"
cp -p "$TOML" "$BACKUP"
echo "-- backed up config to $BACKUP"

toml_changed=0
if grep -qE '^[[:space:]]*card_socket[[:space:]]*=' "$TOML"; then
    echo "-- card_socket: already set, leaving alone"
else
    echo "-- card_socket: enabling (this is what turns phone-approved deploys on)"
    insert_top_level "$TOML" 'card_socket = "/run/tunel-updated/card.sock"'
    toml_changed=1
fi

# Installing the updater must preserve `cp_peer_check`. Absence enables the
# check for `tunel-cp.service`. An explicit value can disable the check or
# select a unit name, including `tunel-cp.service`.
if grep -qE '^[[:space:]]*cp_peer_check[[:space:]]*=' "$TOML"; then
    echo "-- cp_peer_check: set in the config, left alone"
else
    echo "-- cp_peer_check: absent, which means ON at \"tunel-cp.service\""
fi

echo "-- systemctl daemon-reload"
systemctl daemon-reload

echo "-- enabling and starting tunel-updated"
systemctl enable tunel-updated.service
# Restart unconditionally. On a re-run, `enable --now` leaves an active
# process running the old binary after its on-disk executable is replaced.
# This failure caused a subsequent deploy to run the previous updater binary
# despite successful installation checks.
systemctl restart tunel-updated.service

# An active unit may still run the old binary. Require its process start
# time to be at least the installed binary's mtime before reporting success.
bin_mtime=$(stat -c %Y /usr/local/bin/tunel-updated)
started_epoch=$(date -d "$(systemctl show tunel-updated.service -p ExecMainStartTimestamp --value)" +%s 2>/dev/null || echo 0)
if [ "$started_epoch" -lt "$bin_mtime" ]; then
    echo "!! tunel-updated is running a process older than the binary just installed" >&2
    echo "   binary mtime: $(date -d "@$bin_mtime")" >&2
    echo "   process start: $(date -d "@$started_epoch")" >&2
    echo "   the restart did not take; refusing to report success" >&2
    exit 1
fi
echo "-- tunel-updated is running the binary just installed"

echo "-- restarting tunneld (picks up card_socket)"
systemctl restart tunneld.service

# Restore the config if tunneld fails to restart: a bad key can take down
# the phone link needed to recover remotely.
sleep 2
if ! systemctl is-active --quiet tunneld.service; then
    echo "!! tunneld did not come back up" >&2
    if [ "$toml_changed" -eq 1 ]; then
        echo "!! restoring $BACKUP and restarting" >&2
        cp -p "$BACKUP" "$TOML"
        systemctl restart tunneld.service || true
        sleep 2
    fi
    echo "-- tunneld is now: $(systemctl is-active tunneld.service)" >&2
    systemctl status tunneld.service --no-pager -n 30 >&2 || true
    exit 1
fi

echo
echo "=== verification ==="
echo -n "tunneld:       "; systemctl is-active tunneld.service
echo -n "tunel-updated: "; systemctl is-active tunel-updated.service
echo
echo "-- sockets (expect card.sock 0660 root:tunneld, stage.sock 0660 root:tunel-link, admin.sock 0600 root:root)"
ls -l /run/tunel-updated/ 2>&1 || echo "!! /run/tunel-updated missing"
echo
echo "-- state dir (expect 0700 root:root)"
ls -ld /var/lib/tunel-updated 2>&1 || echo "!! /var/lib/tunel-updated missing"
echo
echo "-- config keys now set"
grep -nE '^[[:space:]]*(card_socket|cp_peer_check)[[:space:]]*=' "$TOML" || echo "(none)"
echo
echo "-- pinned signers (expect an empty list: nothing is trusted until you pin it)"
tunel-updated list 2>&1 || true
echo
echo "done."

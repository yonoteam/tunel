#!/usr/bin/env bash
# install-updater.sh — install tunel-updated onto a server that is ALREADY
# provisioned, without re-provisioning it.
#
# install.sh installs this daemon as part of whole-host provisioning and
# preserves an existing server identity unless REPROVISION is set.
# update-deploy.sh and phone bundles deliberately leave tunel-updated itself
# alone. This narrower script bootstraps or replaces only the updater daemon
# and the single tunneld config key that turns the feature on.
#
# Run as root. Idempotent: re-running installs the current binary and leaves an
# already-correct config untouched.
#
#   sudo scripts/install-updater.sh
#
# The updater restarts tunel-cp in the operator's own user manager, so it has
# to be told which account that is. OPERATOR comes from the environment, else
# from SUDO_USER; it must be a non-root account:
#
#   sudo OPERATOR=alice scripts/install-updater.sh
#
# There is no CP_PEER_CHECK variable any more. The cp.sock peer check is on
# unless tunneld.toml says `cp_peer_check = false`, and that default lives in
# the daemon binary, so nothing here has to write it. To check what the live
# machine would do before deploying a build that enforces it, run
# scripts/preflight-cp-peer-check.sh.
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
# An updater built before --operator existed would restart a different
# account's manager than the one named here.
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

# --- tunneld.toml -------------------------------------------------------------
# Every top-level key MUST sit ABOVE the [wg] table header: in TOML a table
# header captures every key that follows it, so a key appended at the end would
# be parsed as wg.<key> and Config would fail to load with a missing field.
# That is why this inserts before [wg] rather than appending.
# Inserts a top-level key above the [wg] table header. Anchors on the WireGuard
# banner comment when it is there, so the key does not land under a heading that
# says the opposite of what it is; falls back to the [wg] line itself.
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

# cp_peer_check is deliberately never written here. An absent key means the
# check is on at "tunel-cp.service"; the only thing a config file can say is
# `false` (off) or a different unit name, and both are the operator's decision
# rather than a side effect of installing the updater. A key already present is
# left exactly as it is.
if grep -qE '^[[:space:]]*cp_peer_check[[:space:]]*=' "$TOML"; then
    echo "-- cp_peer_check: set in the config, left alone"
else
    echo "-- cp_peer_check: absent, which means ON at \"tunel-cp.service\""
fi

# --- bring it up --------------------------------------------------------------
echo "-- systemctl daemon-reload"
systemctl daemon-reload

echo "-- enabling and starting tunel-updated"
systemctl enable tunel-updated.service
# `enable --now` is NOT enough on a re-run: it starts a stopped unit and does
# nothing at all to a running one, so a second invocation installs new bytes
# on disk and leaves the OLD process serving them. That is not theoretical --
# it happened, and the deploy that followed silently exercised the previous
# binary while every check said the install had landed. Restart
# unconditionally.
systemctl restart tunel-updated.service

# Assert the running process really is the binary just installed. `systemctl
# is-active` cannot tell the difference -- the old process is perfectly
# active -- so compare the unit's start time against the binary's mtime. The
# whole point of this script is defeated if it reports success over a stale
# process.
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

# A bad config key makes tunneld fail to load and the phone link dies. Roll the
# config back rather than leaving the operator with a dead tunnel to diagnose.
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

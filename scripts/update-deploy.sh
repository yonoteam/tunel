#!/usr/bin/env bash
# Updates an already-provisioned tunel install in place: new binaries, new web
# app, and any config keys the build has grown since.
#
# Deliberately NOT install.sh. That is the whole-host provisioning path; it
# preserves an existing server identity unless REPROVISION is set, but also
# renders and installs services and configuration outside a bounded code
# update. Nothing here touches the CA, WireGuard keys, VAPID key, or
# /etc/tunel/state.
#
# Run as root (via prompt_pswd), with OPERATOR naming the account that runs
# tunel-cp (SUDO_USER when it is not set). The tunel-cp user unit is NOT restarted here:
# it lives in the operator's own systemd manager and must be restarted from
# that account, which the caller does afterwards.
#
# Does NOT touch tunel-updated, matching the phone bundle's exclusion of the
# root updater from its own deploy set. An incremental update through this
# script therefore leaves tunel-updated on whatever version was last installed
# separately. If that daemon is running and this script updates
# tunneld/tunel-cp/tunel-resident instead, the two are now on different code
# from the same deploy.
#
# DRY_RUN=1 renders and edits config only: no binary is installed, no web app
# is staged, nothing is restarted. It is what the install_dryrun tests drive,
# the same way install.sh's own DRY_RUN is -- config editing is the part of
# this script that has a wrong answer, and it is the part that needs no
# privilege to exercise. ROOT and PREFIX are overridable for the same reason.
set -uo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/lib/config-keys.sh"

ROOT="${ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
PREFIX="${PREFIX:-/etc/tunel}"

# The account that runs tunel-cp: the installed sandbox is readable by its
# primary group alone, and is checked by running it as this account. Same rule
# as install-updater.sh: from the environment, else SUDO_USER, never root.
OPERATOR="${OPERATOR:-${SUDO_USER:-}}"
if [ -z "$OPERATOR" ]; then
    echo "REFUSING: OPERATOR is not set and \$SUDO_USER is empty. Run: sudo OPERATOR=<account> $0" >&2
    exit 1
fi
if [ "$OPERATOR" = "root" ]; then
    echo "REFUSING: OPERATOR must not be root: it is the account that runs tunel-cp" >&2
    exit 1
fi

UPDATER_STORE="${UPDATER_STORE:-/var/lib/tunel-updated}"
refuse_if_deploy_pending "$UPDATER_STORE"

# The preview handoff socket, held as ONE value and written into both configs
# below: tunneld binds it, tunel-cp dials it with an open file descriptor, and
# two literals that drift render fine and fail only at runtime. The same value
# install.sh renders -- under state/, the one directory tunneld.service grants
# with ReadWritePaths= and the one made traversable by group tunel-link.
PREVIEW_SOCKET="$PREFIX/state/preview.sock"

if [ -z "${DRY_RUN:-}" ]; then
    for b in tunneld tunel-cp tunel-resident tunel-sandbox; do
        [ -x "$ROOT/target/release/$b" ] || { echo "REFUSING: $ROOT/target/release/$b is missing; build first"; exit 1; }
    done
    [ -f "$ROOT/pwa/dist/app.js" ] || { echo "REFUSING: pwa/dist/app.js is missing; build the app first"; exit 1; }
fi
[ -f "$PREFIX/cp.toml" ] || { echo "REFUSING: $PREFIX/cp.toml is missing; this is not an updatable install"; exit 1; }
[ -f "$PREFIX/tunneld.toml" ] || { echo "REFUSING: $PREFIX/tunneld.toml is missing; this is not an updatable install"; exit 1; }

die() {
    echo "REFUSING: $*" >&2
    exit 1
}

config_keys_preflight "$PREFIX"

# The sandbox goes in first, before the new tunel-cp is on disk and long before
# anything is restarted: the new tunel-cp starts every resident and app through
# it, and a failure here must leave the running daemons and their binaries as
# they were.
if [ -n "${DRY_RUN:-}" ]; then
    OPERATOR="$OPERATOR" PREFIX="$PREFIX" CP_BIN="$ROOT/target/release/tunel-cp" DRY_RUN=1 "$ROOT/scripts/install-sandbox.sh" ||
        die "the sandbox could not be installed. Nothing has been restarted."
else
    EXPECTED_INTERFACE="$("$ROOT/target/release/tunel-cp" sandbox-interface)" ||
        die "the built tunel-cp does not answer sandbox-interface; rebuild it. Nothing has been changed."
    OPERATOR="$OPERATOR" CP_BIN="$ROOT/target/release/tunel-cp" SRC="$ROOT/target/release/tunel-sandbox" EXPECTED_INTERFACE="$EXPECTED_INTERFACE" \
        "$ROOT/scripts/install-sandbox.sh" ||
        die "the sandbox could not be installed. Nothing has been restarted."
fi

if [ -z "${DRY_RUN:-}" ]; then
    echo "== binaries =="
    for b in tunneld tunel-cp tunel-resident; do
        install -m 755 -o root -g root "$ROOT/target/release/$b" "/usr/local/bin/$b" ||
            die "could not install /usr/local/bin/$b. Nothing has been restarted."
        echo "   /usr/local/bin/$b"
    done
fi

ensure_config_keys "$PREFIX" "$PREVIEW_SOCKET"

if [ -n "${DRY_RUN:-}" ]; then
    echo
    echo "== DRY_RUN: skipping the web app and the restart =="
    exit 0
fi

echo
echo "== web app =="
# dist/ does not carry vapid-pub.txt — the notification key the install
# provisioned — so copying dist over the directory leaves it in place. Do not
# replace the directory wholesale.
cp -R "$ROOT/pwa/dist/." "$PREFIX/pwa/"
chown -R root:root "$PREFIX/pwa"
find "$PREFIX/pwa" -type f -exec chmod 644 {} +
find "$PREFIX/pwa" -type d -exec chmod 755 {} +
echo "   staged; serving $(grep -o 'tunel-shell-[a-f0-9]*' "$PREFIX/pwa/sw.js" | head -1)"
if [ -f "$PREFIX/pwa/vapid-pub.txt" ]; then
    echo "   vapid-pub.txt preserved"
else
    echo "   WARNING: vapid-pub.txt is gone — push notifications will not work"
fi

echo
echo "== restarting tunneld =="
systemctl restart tunneld
sleep 2
systemctl is-active tunneld

# This script restarts tunneld only. The control plane is a user unit and the
# running one still holds the interface it was started with: until it is
# restarted, a changed sandbox interface means every launch is refused with
# "The sandbox on the server is missing or out of date".
echo
echo "== now restart the control plane =="
echo "   Run, as $OPERATOR (not root): systemctl --user restart tunel-cp"
echo "   Until then, launching a resident or an app may be refused, because the running"
echo "   tunel-cp has not met the sandbox that was just installed."

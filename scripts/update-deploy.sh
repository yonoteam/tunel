#!/usr/bin/env bash
# Update binaries, web assets and required config keys on a provisioned server.
#
# Whole-host provisioning belongs to install.sh. It preserves identity unless
# REPROVISION is set but also installs services and configuration beyond a
# code update. This script preserves the CA, WireGuard keys, VAPID key and
# /etc/tunel/state.
#
# Run as root via prompt_pswd. Set OPERATOR to the control-plane account or
# inherit SUDO_USER. The caller must then restart the tunel-cp user unit
# from that account's systemd manager.
#
# The updater requires a separate install, as it does for phone deploys.
# Updating tunneld, tunel-cp and tunel-resident here can leave tunel-updated
# running a different version.
#
# Use DRY_RUN=1 for unprivileged config-editing tests without installing
# binaries, staging web assets or restarting daemons. The ROOT and PREFIX
# overrides let those tests use fixtures.
set -uo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/lib/config-keys.sh"

ROOT="${ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
PREFIX="${PREFIX:-/etc/tunel}"

# Validate the sandbox as the non-root control-plane account. Its primary
# group gets read and execute access to the root-owned sandbox binary.
# Mode 0750 denies access to accounts outside that group unless privileged.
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

# Use one preview-socket value for both configs to avoid paths that parse but
# differ at runtime. The tunnel binds it and the control plane passes an open
# file descriptor over it. Match install.sh's state/ location: tunneld.service
# grants writes there and group tunel-link can traverse it.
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

# Install the required sandbox before replacing tunel-cp or restarting daemons.
# A sandbox failure must leave daemon processes and binaries unchanged.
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
# Copy into the existing directory to preserve the provisioned notification
# key, vapid-pub.txt, which dist/ does not contain.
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

# The running tunel-cp retains its compiled sandbox interface until restarted.
# If that interface differs from the newly installed sandbox, every launch
# refuses with "The sandbox on the server is missing or out of date".
echo
echo "== now restart the control plane =="
echo "   Run, as $OPERATOR (not root): systemctl --user restart tunel-cp"
echo "   Until then, launching a resident or an app may be refused, because the running"
echo "   tunel-cp has not met the sandbox that was just installed."

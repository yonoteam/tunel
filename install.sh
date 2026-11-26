#!/usr/bin/env bash
# Install tunneld and its control plane from source or a prebuilt release.
#
# Source builds require a C compiler, `perl` and `make` because the vendored
# OpenSSL feature of `web-push` builds OpenSSL through openssl-sys. On
# Debian/Ubuntu, install build-essential and perl. Source builds also need
# cargo and Node.js >= 20 / npm for the PWA. Privileged setup needs
# wireguard-tools (wg-quick) and systemd.
#
# Usage:
#   WG_ENDPOINT=myhouse.duckdns.org:51820 ./install.sh   # default /etc/tunel
#   PREFIX=/opt/tunel WG_ENDPOINT=... ./install.sh       # custom prefix
#   DRY_RUN=1 PREFIX=./tmp/install SHARE_DIR=./tmp/share \
#     HOST=10.7.0.1 WG_ENDPOINT=vpn.example.com:51820 \
#     ./install.sh                     # generate files only, no privileged steps
#
# Environment variables:
#   PREFIX         Install/state directory, default /etc/tunel.
#   WG_ADDR        WireGuard address for control/PWA binds, default 10.7.0.1.
#                  It must be the .1 host of its /24. It also determines
#                  subnet_base. Only 51820/udp is public.
#   HOST           TLS SAN and ws_url_hint host, default WG_ADDR. The phone
#                  reaches this address through the tunnel. It is separate
#                  from the public WG_ENDPOINT.
#   WG_ENDPOINT    Required on first install: public IP or dynamic DNS name
#                  plus the UDP port forwarded to this host, e.g.
#                  myhouse.duckdns.org:51820. No default is usable: an address
#                  inside the tunnel subnet cannot establish that tunnel.
#   CLAUDE_BIN     Absolute path to Claude Code. The installer resolves it with
#                  `command -v`, first as OPERATOR, then as the invoking account.
#                  A resident's systemd user-unit PATH excludes ~/.local/bin
#                  and, under lingering, is not inherited from a login shell. An
#                  unresolved name can cause immediate resident exit after
#                  a successful unit launch.
#   CODEX_BIN      Absolute path to Codex, resolved as for CLAUDE_BIN.
#                  A first install needs either harness. Updates keep the
#                  existing config without resolving harness binaries.
#   DYNDNS         Set to 1 to install a dynamic DNS timer on first install.
#   SHARE_DIR      Installed release tree, default /usr/local/share/tunel.
#                  Under DRY_RUN, supply it explicitly beside a scratch PREFIX.
#   UPDATER_STORE  Updater state, default /var/lib/tunel-updated. Updates refuse
#                  while watchdog.json exists. Use a scratch store for dry runs.
#   OPERATOR       Account for the control plane and all residents. Defaults
#                  to SUDO_USER, or the invoking user when unprivileged.
#                  The control plane uses that account's systemd user manager,
#                  which already owns its transient residents: launch and stop
#                  require no polkit rule, system-bus grant or root. Its
#                  ~/.claude holds credentials and transcripts for `--resume`.
#                  The installer adds this account to tunel-link for socket
#                  access and enables lingering so its manager outlives logout.
#                  Root is refused to avoid running models as root against
#                  /root/.claude.
#   REPROVISION    Any nonempty value regenerates the CA, TLS certificate,
#                  WireGuard server key and VAPID key, retiring all enrolments.
#                  Devices must reinstall the CA, rerun `tunneld wg-enroll`
#                  and pair again. The installer rewrites wg0.conf with the new
#                  key and no peers, keeping the previous file as
#                  .superseded-<timestamp>. Without REPROVISION, the installer
#                  preserves the installed server identity.
#   DRY_RUN        Any nonempty value skips privileged steps: interface setup,
#                  systemd installation/enabling and dynamic DNS timer setup.
#                  The tests use this mode unprivileged.
#   TUNNELD_BIN    Already-built binary to use instead of running cargo build.
#   SKIP_PWA_BUILD Any nonempty value skips npm ci/build for hermetic tests.
#                  The installer still copies vapid_pub.txt into pwa_dir so a
#                  previously built pwa/dist or manually staged pwa_dir can use
#                  the public key.
#
# A RELEASE file beside this script selects prebuilt target/release binaries
# and pwa/dist without cargo or npm. A prefix containing vapid_pub.txt, both
# configs and state-cp selects update mode unless REPROVISION is set.
# Updates keep identity/settings and ignore provisioning and harness inputs.
#
# The control-plane peer check defaults on unless tunneld.toml sets
# cp_peer_check = false. The default is compiled in because phone bundles
# cannot carry config files. See `Config::resolved_peer_check` and
# deploy/tunneld.toml.example.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

PREFIX="${PREFIX:-/etc/tunel}"
MODE=first-install
if [ -f "$PREFIX/vapid_pub.txt" ] && [ -f "$PREFIX/tunneld.toml" ] \
   && [ -f "$PREFIX/cp.toml" ] && [ -d "$PREFIX/state-cp" ] \
   && [ -z "${REPROVISION:-}" ]; then
    MODE=update
fi
PREBUILT=0
if [ -f "$SCRIPT_DIR/RELEASE" ]; then
    PREBUILT=1
    TUNNELD_BIN="$SCRIPT_DIR/target/release/tunneld"
    SKIP_PWA_BUILD=1
fi
SHARE_DIR="${SHARE_DIR:-}"
UPDATER_STORE="${UPDATER_STORE:-/var/lib/tunel-updated}"
WG_ADDR="${WG_ADDR:-10.7.0.1}"
HOST="${HOST:-$WG_ADDR}"
WG_ENDPOINT="${WG_ENDPOINT:-}"
# Allocate client addresses in the /24 whose .1 host is WG_ADDR.
WG_SUBNET_BASE="${WG_ADDR%.*}"

# Use one preview socket value for both configs. The tunneld account binds
# it and the control-plane account connects to pass descriptors. Independent
# template literals could disagree without a render error, causing preview
# requests to fail when the control plane connects to an unbound path.
#
# Keep it under state/: tunneld.service permits writes only there, and that
# directory is traversable by tunel-link so the control plane can connect.
PREVIEW_SOCKET="$PREFIX/state/preview.sock"

# Install tunel-cp in the operator's user manager so resident launch/stop
# requires no extra authorisation. Under sudo, default to the invoking user.
# For unprivileged dry runs, default to the current user. Validate the name
# before provisioning or rendering: it is written into the updater's unit,
# and a bad value could otherwise fail only at the first phone deploy.
# Check that the account exists in the privileged block.
OPERATOR="${OPERATOR:-${SUDO_USER:-}}"
if [ -z "$OPERATOR" ] && [ "$(id -u)" -ne 0 ]; then
    OPERATOR="$(id -un)"
fi
echo "== tunel install =="
echo "PREFIX      = $PREFIX"
echo "MODE        = $MODE"
if [ "$MODE" = first-install ]; then
    echo "HOST        = $HOST"
    echo "WG_ADDR     = $WG_ADDR"
    echo "WG_ENDPOINT = ${WG_ENDPOINT:-<unset>}"
fi
echo "OPERATOR    = ${OPERATOR:-<unset>}"
echo "DRY_RUN     = ${DRY_RUN:-<unset>}"

if [ -n "${DRY_RUN:-}" ] && [ -z "$SHARE_DIR" ]; then
    echo "error: DRY_RUN needs SHARE_DIR" >&2
    exit 1
fi
SHARE_DIR="${SHARE_DIR:-/usr/local/share/tunel}"
# Updates apply only checked key additions, without rendering existing configs.
source "$SCRIPT_DIR/scripts/lib/config-keys.sh"

# Build only as an unprivileged user. Cargo executes dependency build.rs and
# proc-macros, and npm ci executes package lifecycle scripts with the caller's
# privileges. Root therefore requires TUNNELD_BIN and SKIP_PWA_BUILD to use
# prebuilt artifacts instead of executing build tooling.
if [ "$(id -u)" -eq 0 ] && { [ -z "${TUNNELD_BIN:-}" ] || [ -z "${SKIP_PWA_BUILD:-}" ]; }; then
    echo "error: refusing to build as root." >&2
    echo "       Build first as an unprivileged user:" >&2
    echo "         cargo build --release -p tunneld -p tunel-cp -p tunel-updated -p tunel-wg-helper -p tunel-sandbox && (cd pwa && npm ci && npm run build)" >&2
    echo "       then re-run as root with prebuilt artifacts:" >&2
    echo "         sudo TUNNELD_BIN=\$PWD/target/release/tunneld SKIP_PWA_BUILD=1 \\" >&2
    echo "              PREFIX=$PREFIX HOST=$HOST \\" >&2
    echo "              WG_ENDPOINT=${WG_ENDPOINT:-<your-public-host>:51820} ./install.sh" >&2
    exit 1
fi

# Use the updater's --operator validation rule. Validate before provisioning
# or building so a typo creates no identity material. Keep this after the
# root-build refusal so root callers first receive the prebuilt instructions.
if [ -z "$OPERATOR" ]; then
    echo "error: OPERATOR is not set and \$SUDO_USER is empty." >&2
    echo "       Set it to the account that should own the control plane:" >&2
    echo "         sudo OPERATOR=\$(id -un) ... ./install.sh" >&2
    exit 1
fi
if [ "$OPERATOR" = "root" ]; then
    echo "error: OPERATOR must not be root." >&2
    echo "       The control plane and every resident run as this account." >&2
    echo "       Root would run models as root against /root/.claude, which" >&2
    echo "       holds neither the credential nor the session transcripts." >&2
    exit 1
fi
if ! printf '%s' "$OPERATOR" | grep -Eq '^[A-Za-z0-9._][A-Za-z0-9._-]{0,31}$'; then
    echo "error: OPERATOR=$OPERATOR is not a valid account name:" >&2
    echo "       use 1 to 32 letters, digits, '.', '_' or '-', not starting with '-'." >&2
    exit 1
fi

if [ "$MODE" = update ]; then
    existing_operator="$(stat -c %U "$PREFIX/state-cp")"
    if [ "$OPERATOR" != "$existing_operator" ]; then
        echo "error: this install belongs to $existing_operator, not $OPERATOR. Nothing has been changed." >&2
        exit 1
    fi
    refuse_if_deploy_pending "$UPDATER_STORE"
    config_keys_preflight "$PREFIX"
fi

# The phone must dial WG_ENDPOINT before the tunnel exists. Deriving it from
# HOST would default to the WireGuard address, which is reachable only through
# that tunnel. Installation and enrolment could succeed while every handshake
# failed. Require a public host and forwarded UDP port instead.
wg_endpoint_error() {
    echo "error: $1" >&2
    echo "       Set WG_ENDPOINT to the host:port the phone's WireGuard client" >&2
    echo "       dials from outside the tunnel: your public IP or dyndns" >&2
    echo "       hostname, plus the UDP port forwarded to this host. E.g." >&2
    echo "         WG_ENDPOINT=myhouse.duckdns.org:51820 ./install.sh" >&2
    exit 1
}
if [ "$MODE" = first-install ]; then
if [ -z "$WG_ENDPOINT" ]; then
    wg_endpoint_error "WG_ENDPOINT is not set, and there is no usable default."
fi
case "$WG_ENDPOINT" in
    *:*) ;;
    *) wg_endpoint_error "WG_ENDPOINT ($WG_ENDPOINT) has no ':<udp-port>' suffix." ;;
esac
case "${WG_ENDPOINT##*:}" in
    ''|*[!0-9]*) wg_endpoint_error "WG_ENDPOINT ($WG_ENDPOINT) has no numeric port after the last ':'." ;;
esac
WG_ENDPOINT_HOST="${WG_ENDPOINT%:*}"
if [ "${WG_ENDPOINT_HOST%.*}" = "$WG_SUBNET_BASE" ]; then
    wg_endpoint_error "WG_ENDPOINT host $WG_ENDPOINT_HOST is inside the wg subnet ${WG_SUBNET_BASE}.0/24, reachable only through the tunnel it is supposed to establish."
fi
fi

mkdir -p "$PREFIX"
mkdir -p "$PREFIX/pwa"

if [ -n "${TUNNELD_BIN:-}" ]; then
    echo "-- using TUNNELD_BIN=$TUNNELD_BIN (skipping build)"
else
    echo "-- building tunneld and the control plane (cargo build --release -p tunneld -p tunel-cp -p tunel-updated -p tunel-wg-helper -p tunel-sandbox)"
    ( cd "$SCRIPT_DIR" && cargo build --release -p tunneld -p tunel-cp -p tunel-updated -p tunel-wg-helper -p tunel-sandbox )
    TUNNELD_BIN="$SCRIPT_DIR/target/release/tunneld"
fi

if [ ! -x "$TUNNELD_BIN" ]; then
    echo "error: tunneld binary not found/executable at $TUNNELD_BIN" >&2
    exit 1
fi

# Check the updater binary before provisioning, even though it is installed
# in the later privileged block. REPROVISION replaces the CA, WireGuard and
# VAPID identity. Discovering a missing binary after that replacement would
# leave every phone unpaired with an incomplete install and no way to recover
# the retired identity. The updater is built beside tunneld, including when
# TUNNELD_BIN selects prebuilt artifacts.
TUNEL_UPDATED_BIN="$(dirname "$TUNNELD_BIN")/tunel-updated"
if [ ! -x "$TUNEL_UPDATED_BIN" ]; then
    echo "error: tunel-updated binary not found/executable at $TUNEL_UPDATED_BIN" >&2
    exit 1
fi
# Check the helper before reprovisioning for the same identity-loss risk,
# although it is installed at the end of the privileged block.
TUNEL_WG_HELPER_BIN="$(dirname "$TUNNELD_BIN")/tunel-wg-helper"
if [ ! -x "$TUNEL_WG_HELPER_BIN" ]; then
    echo "error: tunel-wg-helper binary not found/executable at $TUNEL_WG_HELPER_BIN" >&2
    exit 1
fi

# Check the sandbox before reprovisioning for the same identity-loss risk,
# although it is installed after configuration rendering.
TUNEL_SANDBOX_BIN="$(dirname "$TUNNELD_BIN")/tunel-sandbox"
if [ ! -x "$TUNEL_SANDBOX_BIN" ]; then
    echo "error: tunel-sandbox binary not found/executable at $TUNEL_SANDBOX_BIN" >&2
    exit 1
fi

# Preserve the installed identity unless REPROVISION is requested.
# The command `tunneld provision` overwrites the prefix's identity files, but
# without REPROVISION an existing wg0.conf retains its PrivateKey. Regenerating
# only the prefix would make tunneld.toml and enrolment QRs advertise a key
# the live interface does not use, preventing old and new tunnel handshakes.
#
# Use vapid_pub.txt as the completion sentinel because the provision command
# in `crates/tunneld/src/main.rs` writes it last. An earlier sentinel could
# preserve an interrupted, incomplete prefix, causing subsequent installs to
# fail on missing files such as wg_server.pub.
if [ "$MODE" = update ]; then
    echo "-- preserving the existing server identity"
    ensure_config_keys "$PREFIX" "$PREVIEW_SOCKET"
elif [ -f "$PREFIX/vapid_pub.txt" ] && [ -z "${REPROVISION:-}" ]; then
    echo "-- $PREFIX already provisioned: preserving the existing server identity"
    echo "   (CA, TLS cert, wg server key, VAPID key kept as-is. Set REPROVISION=1"
    echo "    to regenerate them, which retires every existing enrollment)"

    # Preserving tls.crt while changing HOST would render a new ws_url_hint
    # whose host differs from the certificate SAN, causing pairing TLS failures.
    # Warn on a mismatch. Missing openssl or an unreadable certificate skips
    # this diagnostic rather than failing installation.
    if command -v openssl >/dev/null 2>&1 && [ -f "$PREFIX/tls.crt" ]; then
        existing_san="$(openssl x509 -in "$PREFIX/tls.crt" -noout -ext subjectAltName 2>/dev/null \
            | tail -n +2 | tr -d ' ' | sed -e 's/^IPAddress://' -e 's/^DNS://' -e 's/,.*//')" || true
        if [ -n "$existing_san" ] && [ "$existing_san" != "$HOST" ]; then
            echo "" >&2
            echo "warning: requested HOST ($HOST) does not match the SAN on the" >&2
            echo "         preserved TLS certificate ($existing_san). Provisioning was" >&2
            echo "         skipped, so tls.crt is NOT being regenerated for the new host:" >&2
            echo "         reaching the daemon at $HOST will fail TLS validation until" >&2
            echo "         this host is re-provisioned with REPROVISION=1 (which retires" >&2
            echo "         every existing enrollment)." >&2
            echo "" >&2
        fi
    fi
else
    if [ -f "$PREFIX/vapid_pub.txt" ]; then
        echo "-- REPROVISION set: regenerating the CA, TLS cert, wg server key and VAPID key"
        echo "   This retires every existing enrollment. Each device must re-install"
        echo "   the CA, be re-enrolled with \`tunneld wg-enroll\`, and be re-paired."
        echo "   /etc/wireguard/wg0.conf is rewritten below for the new key."
    fi
    echo "-- provisioning into $PREFIX"
    "$TUNNELD_BIN" provision --host "$HOST" --out-dir "$PREFIX"
fi

if [ "$MODE" = first-install ]; then
    WG_SERVER_PUB="$(cat "$PREFIX/wg_server.pub")"
fi

PWA_STAGED=0
if [ "$PREBUILT" -eq 1 ]; then
    cp -R "$SCRIPT_DIR/pwa/dist/." "$PREFIX/pwa/"
    PWA_STAGED=1
elif [ -z "${SKIP_PWA_BUILD:-}" ]; then
    echo "-- building the PWA (npm ci && npm run build in pwa/)"
    ( cd "$SCRIPT_DIR/pwa" && npm ci && npm run build )
    install -d "$PREFIX/pwa"
    cp -R "$SCRIPT_DIR/pwa/dist/." "$PREFIX/pwa/"
    PWA_STAGED=1
fi
# The service worker fetches /vapid-pub.txt rather than the provisioned filename.
cp "$PREFIX/vapid_pub.txt" "$PREFIX/pwa/vapid-pub.txt"

# Enable card_socket for phone-approved deploys. Its socket mode provides
# channel authentication independently of the daemon's Noise identity.
#
# Leave cp_peer_check commented out to select the compiled-in default.
# A config-only default would not reach servers updated by phone, because
# phone bundles cannot carry config files.
if [ "$MODE" = first-install ]; then
echo "-- cp_peer_check: on by default (set cp_peer_check = false in tunneld.toml to turn it off)"

echo "-- rendering $PREFIX/tunneld.toml"
sed \
    -e "s#__HOST__#${HOST}#g" \
    -e "s#__WG_ADDR__#${WG_ADDR}#g" \
    -e "s#__WG_SUBNET_BASE__#${WG_SUBNET_BASE}#g" \
    -e "s#__WG_SERVER_PUB__#${WG_SERVER_PUB}#g" \
    -e "s#__WG_ENDPOINT__#${WG_ENDPOINT}#g" \
    -e "s#__PREFIX__#${PREFIX}#g" \
    -e "s#__PREVIEW_SOCKET__#${PREVIEW_SOCKET}#g" \
    -e 's|^# card_socket = |card_socket = |' \
    "$SCRIPT_DIR/deploy/tunneld.toml.example" \
    > "$PREFIX/tunneld.toml"
fi

echo "-- rendering $PREFIX/tunneld.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    "$SCRIPT_DIR/deploy/tunneld.service" \
    > "$PREFIX/tunneld.service"

# Render the updater unit during dry runs so tests can inspect it without
# privileged steps. The updater uses CLI flags rather than a config file.
echo "-- rendering $PREFIX/tunel-updated.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    -e "s#__OPERATOR__#${OPERATOR}#g" \
    "$SCRIPT_DIR/deploy/tunel-updated.service" \
    > "$PREFIX/tunel-updated.service"

# The firewall restricts control/PWA ports 8080/8443/9443 and app ports
# 8600-8799 to wg0 as an additional network restriction. Rendering requires
# no privilege, so dry runs include it.
echo "-- installing $PREFIX/wg0-firewall.sh"
install -m 755 "$SCRIPT_DIR/deploy/wg0-firewall.sh" "$PREFIX/wg0-firewall.sh"
echo "-- rendering $PREFIX/wg0-firewall.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    "$SCRIPT_DIR/deploy/wg0-firewall.service" \
    > "$PREFIX/wg0-firewall.service"

# Resolve harness paths for the first-install config. A resident's systemd
# user-unit PATH excludes ~/.local/bin and, under lingering, is not inherited
# from a login shell. A bare name may resolve for this script's caller but
# fail inside a resident even after systemd-run reports a successful launch.
# Render the config and unit during dry runs for unprivileged inspection.
if [ "$MODE" = first-install ]; then
if [ -z "${CLAUDE_BIN:-}" ]; then
    # Look up the per-user harness as the operator first. Under sudo, root's
    # PATH normally does not include the operator's installation.
    _op="${OPERATOR:-}"
    if [ -n "$_op" ] && command -v runuser >/dev/null 2>&1; then
        CLAUDE_BIN="$(runuser -l "$_op" -c 'command -v claude' 2>/dev/null || true)"
    fi
    [ -n "${CLAUDE_BIN:-}" ] || CLAUDE_BIN="$(command -v claude 2>/dev/null || true)"
    unset _op
fi
case "$CLAUDE_BIN" in
    "") ;;
    /*) ;;
    *)
        echo "error: CLAUDE_BIN must be an absolute path (got '$CLAUDE_BIN')." >&2
        echo "       A bare name does not resolve in a resident's unit." >&2
        exit 1
        ;;
esac
[ -z "$CLAUDE_BIN" ] || echo "-- harness binary: $CLAUDE_BIN"

# Resolve Codex for the same systemd PATH constraint as Claude Code.
# Either harness is sufficient. If one is absent, keep its shipped default.
# A bare Codex name can cause immediate exit after a successful unit launch.
if [ -z "${CODEX_BIN:-}" ]; then
    _op="${OPERATOR:-}"
    if [ -n "$_op" ] && command -v runuser >/dev/null 2>&1; then
        CODEX_BIN="$(runuser -l "$_op" -c 'command -v codex' 2>/dev/null || true)"
    fi
    [ -n "${CODEX_BIN:-}" ] || CODEX_BIN="$(command -v codex 2>/dev/null || true)"
    unset _op
fi
case "${CODEX_BIN:-}" in
    "")
        echo "-- second harness: codex not found. Leaving codex_bin as shipped." >&2
        echo "   A phone that chooses Codex will start a resident that dies at once." >&2
        echo "   To enable Codex, set codex_bin to its absolute path in $PREFIX/cp.toml." >&2
        echo "   Then run systemctl --user restart tunel-cp as $OPERATOR." >&2
        ;;
    /*) echo "-- second harness: $CODEX_BIN" ;;
    *)
        echo "error: CODEX_BIN must be an absolute path (got '$CODEX_BIN')." >&2
        echo "       A bare name does not resolve in a resident's unit." >&2
        exit 1
        ;;
esac
if [ -z "$CLAUDE_BIN" ] && [ -z "${CODEX_BIN:-}" ]; then
    echo "error: no harness found. Set CLAUDE_BIN or CODEX_BIN to an absolute path and run this again." >&2
    exit 1
fi

# An unset BROWSE_ROOT leaves browsing and phone launches disabled rather
# than selecting a default root. Reject the sed delimiter in an explicit
# value so substitution cannot silently corrupt the rendered config.
case "${BROWSE_ROOT:-}" in
    *"|"*)
        echo "!! BROWSE_ROOT may not contain '|': ${BROWSE_ROOT}" >&2
        exit 1
        ;;
esac
if [ -n "${BROWSE_ROOT:-}" ]; then
    echo "-- browsable root: $BROWSE_ROOT"
    browse_root_line="browse_root = \"${BROWSE_ROOT}\""
else
    echo "-- browsable root: none (launching from the app is off)"
    browse_root_line="# browse_root = \"/home/you/Programs\""
fi

echo "-- rendering $PREFIX/cp.toml"
sed -e "s#__PREFIX__#${PREFIX}#g" \
    -e "s#__PREVIEW_SOCKET__#${PREVIEW_SOCKET}#g" \
    ${CLAUDE_BIN:+-e "s#^claude_bin = .*#claude_bin = \"${CLAUDE_BIN}\"#"} \
    ${CODEX_BIN:+-e "s#^codex_bin = .*#codex_bin = \"${CODEX_BIN}\"#"} \
    -e "s|^# browse_root = .*|${browse_root_line}|" \
    "$SCRIPT_DIR/deploy/cp.toml.example" > "$PREFIX/cp.toml"
fi
echo "-- rendering $PREFIX/tunel-cp.service"
sed -e "s#__PREFIX__#${PREFIX}#g" "$SCRIPT_DIR/deploy/tunel-cp.service" > "$PREFIX/tunel-cp.service"

# Install tunel-sandbox and its AppArmor profile before restarting anything:
# residents and apps require them to launch. Failure ends installation.
# In DRY_RUN, the helper renders the profile and prints intended commands
# without installing it.
if [ -n "${DRY_RUN:-}" ]; then
    OPERATOR="$OPERATOR" PREFIX="$PREFIX" CP_BIN="$(dirname "$TUNNELD_BIN")/tunel-cp" SRC="$TUNEL_SANDBOX_BIN" DRY_RUN=1 \
        "$SCRIPT_DIR/scripts/install-sandbox.sh"
else
    EXPECTED_INTERFACE="$("$(dirname "$TUNNELD_BIN")/tunel-cp" sandbox-interface)" || {
        echo "error: the built tunel-cp does not answer sandbox-interface. Rebuild it" >&2
        exit 1
    }
    OPERATOR="$OPERATOR" CP_BIN="$(dirname "$TUNNELD_BIN")/tunel-cp" SRC="$TUNEL_SANDBOX_BIN" EXPECTED_INTERFACE="$EXPECTED_INTERFACE" \
        "$SCRIPT_DIR/scripts/install-sandbox.sh"
fi

WG_HELPER_OK=1
RELOGIN_NEEDED=0
if [ -z "${DRY_RUN:-}" ]; then
    # Require a real operator account for the control plane and residents.
    # Root was refused before provisioning: it would run models as root using
    # /root/.claude, without the operator's credentials or resume transcripts.
    if ! id "$OPERATOR" >/dev/null 2>&1; then
        echo "error: OPERATOR=$OPERATOR is not an account on this host." >&2
        exit 1
    fi
    OPERATOR_UID="$(id -u "$OPERATOR")"
    OPERATOR_GROUP="$(id -gn "$OPERATOR")"
    OPERATOR_HOME="$(getent passwd "$OPERATOR" | cut -d: -f6)"
    if [ -z "$OPERATOR_HOME" ] || [ ! -d "$OPERATOR_HOME" ]; then
        echo "error: OPERATOR=$OPERATOR has no home directory on this host." >&2
        echo "       Residents read the credential and the session transcripts" >&2
        echo "       from \$HOME/.claude. Without a home there is nothing to read." >&2
        exit 1
    fi

    # GNU install rejects identical source/destination inodes. Reinstalling from
    # an already-installed TUNNELD_BIN would therefore abort under set -e.
    # For identical inodes, reapply the mode without copying.
    install_bin() {
        if [ ! -x "$1" ]; then
            echo "error: $1 not found or not executable" >&2
            exit 1
        fi
        if [ "$1" -ef "$2" ]; then
            echo "-- $2 is already the built binary. Leaving it in place"
            chmod 755 "$2"
        else
            install -m 755 "$1" "$2"
        fi
    }

    echo "-- installing tunneld binary to /usr/local/bin"
    install_bin "$TUNNELD_BIN" /usr/local/bin/tunneld

    echo "-- installing tunel-updated binary to /usr/local/bin"
    install_bin "$TUNEL_UPDATED_BIN" /usr/local/bin/tunel-updated

    echo "-- creating tunneld system user (if missing)"
    if ! id tunneld >/dev/null 2>&1; then
        useradd --system --no-create-home --shell /usr/sbin/nologin tunneld
    fi

    # Separate daemon accounts keep their state files inaccessible to each
    # other. The tunel-link group grants the operator/control plane and tunneld
    # access to shared sockets, including cp.sock and preview.sock. It also
    # permits residents to stage deploys through the updater. Restrict group
    # membership to these accounts.
    echo "-- creating tunel-link group (if missing)"
    if ! getent group tunel-link >/dev/null 2>&1; then
        groupadd --system tunel-link
    fi
    usermod -aG tunel-link tunneld
    usermod -aG tunel-link "$OPERATOR"

    # Keep the prefix root-owned and non-writable by tunneld so a compromised
    # daemon cannot replace root-executed helpers, environment files or units.
    # Only state/ is daemon-writable, for runtime files that root never executes.
    # Use explicit chown/chmod to permit idempotent runs: GNU install rejects
    # identical source/destination paths.
    chown root:root "$PREFIX"
    chmod 755 "$PREFIX"

    # Mode 0710 grants tunneld full access and tunel-link traversal without
    # directory listing. Members can connect to known sockets after their modes
    # are set but cannot read the daemon's 0600 key/registry files. Mode 0700
    # would block control-plane connections. Mode 0750 would unnecessarily permit
    # enumerating directory entries. Traversal permission alone lets a member
    # read file metadata for a known name. Group read additionally permits
    # listing the directory.
    install -d -m 710 -o tunneld -g tunel-link "$PREFIX/state"

    # The daemon must read these private keys. Keep them owner-only.
    for key in tls.key vapid.pem; do
        if [ -f "$PREFIX/$key" ]; then
            chown tunneld:tunneld "$PREFIX/$key"
            chmod 600 "$PREFIX/$key"
        fi
    done
    # Only root needs CA signing and wg-quick keys. Deny the daemon access.
    for key in ca.key wg_server.key; do
        if [ -f "$PREFIX/$key" ]; then
            chown root:root "$PREFIX/$key"
            chmod 600 "$PREFIX/$key"
        fi
    done
    # Public material can be world-readable. Root ownership prevents the daemon
    # from replacing the files it serves.
    for pub in ca.crt tls.crt wg_server.pub vapid_pub.txt; do
        [ -f "$PREFIX/$pub" ] && chmod 644 "$PREFIX/$pub"
    done

    if [ "$MODE" = first-install ]; then
    echo "-- creating wg interface (wg0)"
    if command -v wg-quick >/dev/null 2>&1; then
        WG_PRIV="$(cat "$PREFIX/wg_server.key")"
        WG_CONF="/etc/wireguard/wg0.conf"
        mkdir -p /etc/wireguard
        # REPROVISION regenerated the server key. Rewrite wg0.conf so the interface,
        # tunneld.toml and enrolment QRs agree. Keeping the previous PrivateKey would
        # prevent handshakes even though installation succeeded.
        #
        # Drop the existing peers: their client configs pin the previous server key
        # and cannot handshake with the new one. Keeping them would reserve low
        # addresses unnecessarily. Retain the previous config alongside the new one
        # so an accidental reprovision's interface configuration can be recovered.
        if [ -f "$WG_CONF" ] && [ -n "${REPROVISION:-}" ]; then
            WG_CONF_BAK="$WG_CONF.superseded-$(date +%Y%m%d%H%M%S)"
            echo "-- rewriting $WG_CONF for the regenerated server key"
            echo "   (previous file kept at $WG_CONF_BAK. Every device must re-enroll)"
            cp -a "$WG_CONF" "$WG_CONF_BAK"
            # Stop the interface using the old config before replacing it. Bringing it
            # up again loads the new key. Prefer wg-quick down to remove its routes,
            # with ip link del as fallback for a manually created interface.
            if ip link show wg0 >/dev/null 2>&1; then
                wg-quick down wg0 >/dev/null 2>&1 || ip link del wg0 >/dev/null 2>&1 || true
            fi
            rm -f "$WG_CONF"
        fi
        if [ ! -f "$WG_CONF" ]; then
            cat > "$WG_CONF" <<EOF
[Interface]
PrivateKey = ${WG_PRIV}
Address = ${WG_ADDR}/24
ListenPort = 51820
EOF
            chmod 600 "$WG_CONF"
        fi
        systemctl enable --now wg-quick@wg0
    else
        echo "warning: wg-quick not found. Skipping wg interface setup (install wireguard-tools)" >&2
    fi
    fi

    echo "-- enabling wg0 firewall"
    if command -v nft >/dev/null 2>&1; then
        install -m 644 "$PREFIX/wg0-firewall.service" /etc/systemd/system/wg0-firewall.service
        systemctl daemon-reload
        systemctl enable --now wg0-firewall.service
    else
        echo "warning: nft not found. Skipping wg0 firewall (install nftables, then: systemctl enable --now wg0-firewall.service)" >&2
    fi

    echo "-- installing systemd unit"
    install -m 644 "$PREFIX/tunneld.service" /etc/systemd/system/tunneld.service
    systemctl daemon-reload
    systemctl enable tunneld.service
    # A running tunneld retains its old binary and socket ownership after
    # reinstallation. Restart it to load the new code and apply tunel-link
    # socket access. Without access, the control plane logs connect errors and
    # retries. Use try-restart before start: an inactive first install
    # then starts only once, instead of starting and immediately restarting.
    systemctl try-restart tunneld.service
    systemctl start tunneld.service

    # Let systemd create the updater's state/runtime directories from the unit:
    # /var/lib/tunel-updated at 0700 and /run/tunel-updated at the default 0755.
    # Creating the runtime directory manually at 0700 would prevent tunneld and
    # the operator from traversing to card.sock/stage.sock despite their socket
    # modes, causing connection failures. Dry-run installation checks do not
    # start the system unit and cannot verify its runtime directory mode.
    echo "-- installing tunel-updated's systemd unit"
    install -m 644 "$PREFIX/tunel-updated.service" /etc/systemd/system/tunel-updated.service
    systemctl daemon-reload
    systemctl enable tunel-updated.service
    # Load a replaced updater binary on reinstall without a redundant restart
    # on first install.
    systemctl try-restart tunel-updated.service
    systemctl start tunel-updated.service

    # The helper removes WireGuard peers for phone device removal. Its separate
    # installer also supports upgrades. Failure does not undo the other working
    # components. Report the retry command instead.
    echo "-- installing tunel-wg-helper"
    if ! PREFIX="$PREFIX" BIN_DIR=/usr/local/bin SRC="$TUNEL_WG_HELPER_BIN" \
            "$SCRIPT_DIR/scripts/install-wg-helper.sh"; then
        WG_HELPER_OK=0
        echo "warning: tunel-wg-helper was not installed, so removing a device from a phone" >&2
        echo "         will not work yet. Retry with: sudo PREFIX=$PREFIX /usr/local/share/tunel/scripts/install-wg-helper.sh" >&2
    fi

    # The operator's daemon and terminal CLI open the same registry and store,
    # so state-cp must be operator-owned at 0700. A service-account-only directory
    # would deny the terminal commands. Using sudo would put residents in root's
    # manager using /root/.claude rather than the operator's harness state.
    install -d -m 700 -o "$OPERATOR" -g "$OPERATOR_GROUP" "$PREFIX/state-cp"

    echo "-- installing the control plane"
    install_bin "$(dirname "$TUNNELD_BIN")/tunel-cp" /usr/local/bin/tunel-cp
    install_bin "$(dirname "$TUNNELD_BIN")/tunel-resident" /usr/local/bin/tunel-resident

    # Use the operator's user manager for resident launch/stop without a system
    # manager grant. A system-unit service account cannot safely receive a
    # unit-name-scoped StartTransientUnit grant: the caller chooses User and
    # ExecStart, and authorisation has no unit detail for a unit being created.
    #
    # Remove any superseded system unit to prevent contention with the user unit
    # over the registry, store and adapter socket. Remove its polkit rule too,
    # so the unnecessary system-unit management grant is not left in place.
    if [ -f /etc/systemd/system/tunel-cp.service ]; then
        echo "-- removing the superseded system-wide tunel-cp.service"
        systemctl disable --now tunel-cp.service || true
        rm -f /etc/systemd/system/tunel-cp.service
        systemctl daemon-reload
    fi
    if [ -f /etc/polkit-1/rules.d/50-tunel-resident.rules ]; then
        echo "-- removing the superseded polkit rule (no privilege is granted any more)"
        rm -f /etc/polkit-1/rules.d/50-tunel-resident.rules
    fi

    echo "-- installing the control plane user unit for $OPERATOR"
    OPERATOR_UNIT_DIR="$OPERATOR_HOME/.config/systemd/user"
    # Create missing directories without changing existing modes. Running
    # install -d on an existing ~/.config would widen a common 0700 directory
    # to 0755 as an unrelated side effect of installing this unit.
    for d in "$OPERATOR_HOME/.config" "$OPERATOR_HOME/.config/systemd" "$OPERATOR_UNIT_DIR"; do
        [ -d "$d" ] || install -d -m 755 -o "$OPERATOR" -g "$OPERATOR_GROUP" "$d"
    done
    install -m 644 -o "$OPERATOR" -g "$OPERATOR_GROUP" \
        "$PREFIX/tunel-cp.service" "$OPERATOR_UNIT_DIR/tunel-cp.service"

    # Without lingering, the user manager stops at logout and does not start at
    # boot. The control plane and every resident's watch/stop path require it.
    echo "-- enabling linger for $OPERATOR (its user manager must outlive logout)"
    loginctl enable-linger "$OPERATOR"

    # The command `runuser` does not set XDG_RUNTIME_DIR, which systemctl --user
    # uses to locate the manager. Wait for lingering to start the manager and
    # create /run/user/<uid> before using it.
    OPERATOR_RUNTIME_DIR="/run/user/$OPERATOR_UID"
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        [ -d "$OPERATOR_RUNTIME_DIR" ] && break
        sleep 1
    done
    if [ -d "$OPERATOR_RUNTIME_DIR" ]; then
        runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
            systemctl --user daemon-reload
        runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
            systemctl --user enable --now tunel-cp.service
        # The command `enable --now` leaves an already-running unit on its current
        # binary. Restart it to load the installed version.
        runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
            systemctl --user try-restart tunel-cp.service
        # A running user manager retains its supplementary groups and passes them
        # to new services. Restarting tunel-cp after usermod cannot add tunel-link
        # if the manager predates that change. Report the required manager restart:
        # terminating the manager also stops the operator's desktop session's
        # user services.
        if ! runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
             systemctl --user show tunel-cp.service --property=ActiveState --value \
             2>/dev/null | grep -q '^active$'; then
            echo "warning: tunel-cp.service is not active for $OPERATOR." >&2
            echo "         Check its journal:" >&2
            echo "           journalctl --user -u tunel-cp.service -n 30" >&2
        fi
        # An active control plane may still lack permission to open cp.sock and
        # retry indefinitely. Check tunel-link membership on the running manager,
        # whose groups were fixed at start and are inherited by its services.
        LINK_GID="$(getent group tunel-link | cut -d: -f3)"
        MANAGER_PID="$(systemctl show "user@$(id -u "$OPERATOR").service" \
            --property=MainPID --value 2>/dev/null)"
        if [ -n "$LINK_GID" ] && [ -n "$MANAGER_PID" ] && [ "$MANAGER_PID" != "0" ] \
           && ! bash "$SCRIPT_DIR/deploy/proc-has-group.sh" "$MANAGER_PID" "$LINK_GID"; then
            RELOGIN_NEEDED=1
        fi
    else
        echo "warning: $OPERATOR_RUNTIME_DIR did not appear, so the control plane" >&2
        echo "         was staged but not started. Log in as $OPERATOR and run:" >&2
        echo "           systemctl --user enable --now tunel-cp.service" >&2
    fi

    if [ "$MODE" = first-install ] && [ "${DYNDNS:-0}" = 1 ]; then
    echo "-- installing dyndns updater + timer"
    install -m 755 "$SCRIPT_DIR/deploy/dyndns-update.sh" "$PREFIX/dyndns-update.sh"
    install -m 644 "$SCRIPT_DIR/deploy/dyndns-update.service" /etc/systemd/system/dyndns-update.service
    sed -i "s#__PREFIX__#${PREFIX}#g" /etc/systemd/system/dyndns-update.service
    install -m 644 "$SCRIPT_DIR/deploy/dyndns-update.timer" /etc/systemd/system/dyndns-update.timer
    if [ ! -f "$PREFIX/dyndns-update.env" ]; then
        cat > "$PREFIX/dyndns-update.env" <<'EOF'
# Fill in and re-run: systemctl restart dyndns-update.timer
DYNDNS_HOST=
DYNDNS_TOKEN=
EOF
        chmod 600 "$PREFIX/dyndns-update.env"
        echo "note: edit $PREFIX/dyndns-update.env with your dyndns provider's host/token"
    fi
    systemctl daemon-reload
    systemctl enable --now dyndns-update.timer
    fi
else
    install -d -m 700 "$PREFIX/state-cp"
    echo "-- DRY_RUN set: skipping wg interface and systemd install/enable"
    if [ "$MODE" = first-install ]; then
        echo "-- DRY_RUN: would create wg0 with Address = $WG_ADDR/24"
        if [ "${DYNDNS:-0}" = 1 ]; then
            echo "-- DRY_RUN: would install and enable dyndns-update.timer"
        fi
    fi
    echo "-- DRY_RUN: would install tunel-wg-helper"
    if [ "${TUNEL_TEST_ONLY_WG_HELPER_FAIL:-0}" = 1 ]; then
        WG_HELPER_OK=0
    fi
    if [ "${TUNEL_TEST_ONLY_MANAGER_LACKS_GROUP:-0}" = 1 ]; then
        RELOGIN_NEEDED=1
    fi
fi

# Keep installed helpers beside their binaries. Do not preserve source
# ownership in this tree, which root subsequently executes through sudo.
if [ "$SCRIPT_DIR" -ef "$SHARE_DIR" ]; then
    echo "-- share copy skipped: already running from $SHARE_DIR"
else
    share_stage="$SHARE_DIR.new.$$"
    install -d -m 755 "$share_stage/target/release"
    cp "$SCRIPT_DIR/install.sh" "$share_stage/install.sh"
    cp -R "$SCRIPT_DIR/scripts" "$SCRIPT_DIR/deploy" "$share_stage/"
    for binary in tunneld tunel-cp tunel-resident tunel-updated tunel-wg-helper tunel-sandbox; do
        install -m 755 "$(dirname "$TUNNELD_BIN")/$binary" "$share_stage/target/release/$binary"
    done
    if [ "$PREBUILT" -eq 1 ]; then
        cp "$SCRIPT_DIR/RELEASE" "$share_stage/RELEASE"
    fi
    if [ "$PWA_STAGED" -eq 1 ]; then
        install -d -m 755 "$share_stage/pwa"
        cp -R "$SCRIPT_DIR/pwa/dist" "$share_stage/pwa/dist"
    fi
    if [ -z "${DRY_RUN:-}" ]; then
        chown -R root:root "$share_stage"
    fi
    chmod -R go-w "$share_stage"
    if [ -e "$SHARE_DIR" ]; then
        mv "$SHARE_DIR" "$SHARE_DIR.previous.$(date +%Y%m%d-%H%M%S).$$"
    fi
    mv "$share_stage" "$SHARE_DIR"
    echo "-- installed release tree in $SHARE_DIR"
fi

# Publish installed metadata only after all parts and the manager-group check finish.
source "$SCRIPT_DIR/deploy/desk-parts.env"
if [ "$PREBUILT" -eq 1 ]; then
    VERSION="$(cat "$SCRIPT_DIR/RELEASE")"
else
    VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$SCRIPT_DIR/Cargo.toml")+checkout"
fi
if [ -n "${DRY_RUN:-}" ]; then
    SANDBOX_INTERFACE="$("$(dirname "$TUNNELD_BIN")/tunel-cp" sandbox-interface)"
else
    SANDBOX_INTERFACE="$(/usr/local/bin/tunel-cp sandbox-interface)"
fi
if [ "$WG_HELPER_OK" -eq 0 ]; then
    WG_HELPER=0
fi
python3 - "$PREFIX/installed.json" "$VERSION" "$OPERATOR" "$SANDBOX_INTERFACE" \
    "$UPDATER" "$WG_HELPER" "$UNITS" "$CONFIG" <<'PY'
import json
import sys

path, version, operator, *parts = sys.argv[1:]
names = ("sandbox_interface", "updater", "wg_helper", "units", "config")
with open(path, "w", encoding="utf-8") as stream:
    json.dump({"schema": 1, "version": version, "operator": operator,
               "parts": dict(zip(names, map(int, parts)))}, stream)
    stream.write("\n")
PY
chmod 644 "$PREFIX/installed.json"

echo
echo "== install.sh done =="
if [ "$WG_HELPER_OK" -eq 0 ]; then
    echo "Retry the device helper: sudo PREFIX=$PREFIX /usr/local/share/tunel/scripts/install-wg-helper.sh"
fi
if [ "$RELOGIN_NEEDED" -eq 1 ]; then
    echo "Restart this computer before launching a resident from your phone."
fi
if [ "$MODE" = update ]; then
    echo "The configs were kept as they are. Change settings in $PREFIX/cp.toml and $PREFIX/tunneld.toml."
else
if [ -z "$CLAUDE_BIN" ]; then
    echo "Claude Code was not found. Its config was left as shipped."
fi
cat <<EOF

Next steps (manual):
  1. Forward UDP ${WG_ENDPOINT##*:} on your router to this host.
  2. Add each phone or tablet with the guided setup, and follow its steps:
       sudo /usr/local/bin/tunneld add-device --config $PREFIX/tunneld.toml
  3. Start a resident, as ${OPERATOR:-the operator} (NOT under sudo, because residents run in
     that account's own systemd manager and read its ~/.claude):
       /usr/local/bin/tunel-cp --config $PREFIX/cp.toml start --dir /path/to/project
     Check the control plane with: systemctl --user status tunel-cp.service
EOF
fi
if [ "$RELOGIN_NEEDED" -eq 1 ]; then
    exit 10
fi

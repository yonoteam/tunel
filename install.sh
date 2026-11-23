#!/usr/bin/env bash
# install.sh — replicable install for tunneld (spec §8).
#
# BUILD DEPENDENCIES: a C compiler, `perl`, and `make` are required even
# though this is a Rust project — `web-push`'s vendored-OpenSSL feature
# (crates/tunneld/Cargo.toml) builds OpenSSL from source, and its build
# script (openssl-sys/vendored via the `openssl` crate) shells out to a C
# toolchain and perl. On Debian/Ubuntu: `apt install build-essential perl`.
# Also requires the Rust toolchain (cargo), Node.js >= 20 / npm (to build the
# PWA in pwa/) and, for the privileged steps, `wireguard-tools` (wg-quick)
# and systemd.
#
# Usage:
#   WG_ENDPOINT=myhouse.duckdns.org:51820 ./install.sh   # install to /etc/tunel
#   PREFIX=/opt/tunel WG_ENDPOINT=... ./install.sh       # custom prefix
#   DRY_RUN=1 PREFIX=./tmp/install SHARE_DIR=./tmp/share \
#     HOST=10.7.0.1 WG_ENDPOINT=vpn.example.com:51820 \
#     ./install.sh                     # generate files only, no privileged steps
#
# Env vars:
#   PREFIX        install/state directory (default /etc/tunel)
#   WG_ADDR       the wg interface address the control/PWA ports bind to
#                 (default 10.7.0.1); only 51820/udp is ever public. If
#                 overridden, it must be the .1 host inside its /24.
#                 subnet_base is rendered from this address too
#   HOST          the TLS SAN used during `tunneld provision` and the host
#                 embedded in ws_url_hint (default: $WG_ADDR). This is the
#                 address the phone reaches the daemon at *through* the
#                 tunnel; it is NOT the wg endpoint — that is WG_ENDPOINT's
#                 job
#   WG_ENDPOINT   REQUIRED on first install. host:port the phone's client dials from
#                 OUTSIDE the tunnel — your public IP or dyndns name plus the
#                 UDP port forwarded to this host, e.g.
#                 myhouse.duckdns.org:51820. There is no default: an endpoint
#                 inside the wg subnet is reachable only through the tunnel
#                 it is supposed to establish, so the install refuses one
#   CLAUDE_BIN    absolute path to the harness binary a resident runs
#                 (default: whatever `command -v claude` finds for OPERATOR,
#                 then for the invoking account). It must be absolute: a
#                 resident is a systemd user unit, whose PATH excludes
#                 ~/.local/bin and, under lingering, is inherited from no
#                 login shell, so a bare name does not resolve there — while
#                 the launch still succeeds, leaving a resident that dies at
#                 once with nothing explaining why
#   CODEX_BIN     absolute path to Codex, resolved the same way as CLAUDE_BIN.
#                 A first install needs either harness. An update uses the
#                 existing configuration without resolving either one
#   DYNDNS        install a dynamic DNS timer only when set to 1 on first install
#   SHARE_DIR     installed release tree (default /usr/local/share/tunel).
#                 Required explicitly under DRY_RUN, alongside scratch PREFIX
#   UPDATER_STORE updater state (default /var/lib/tunel-updated). Updates refuse
#                 while its watchdog.json exists. Dry runs name a scratch store
#   OPERATOR      the account the control plane and every resident run as
#                 (default: $SUDO_USER, i.e. whoever ran `sudo ./install.sh`;
#                 when not running as root, the invoking user). tunel-cp is
#                 installed as a *user* unit in this account's own systemd
#                 manager, so residents land in a manager that account already
#                 owns — no polkit rule, no system-bus grant and no root
#                 anywhere on the launch or stop path — and reach ~/.claude,
#                 which holds the credential and the session transcripts
#                 `--resume` needs, at its real path. This account is also
#                 added to the tunel-link group so it can reach tunneld's
#                 socket, and `loginctl enable-linger` is run for it so its
#                 manager survives logout. Must not be root: a root control
#                 plane would run models as root against /root/.claude
#   REPROVISION   when set (to any non-empty value), regenerate the CA, TLS
#                 cert, wg server key and VAPID key even though $PREFIX
#                 already holds them. This RETIRES EVERY EXISTING
#                 ENROLLMENT: devices must re-install the CA, re-run
#                 `tunneld wg-enroll` and re-pair. /etc/wireguard/wg0.conf is
#                 rewritten for the new key (its peers dropped, the previous
#                 file kept as .superseded-<timestamp>). Without
#                 it, an install over an existing prefix keeps the server
#                 identity that is already live
#   DRY_RUN       when set (to any non-empty value), skip every privileged
#                 step (wg interface, systemd install/enable, dyndns
#                 timer/cron install) — used by the test suite and safe to
#                 run unprivileged
#   TUNNELD_BIN   path to an already-built tunneld binary; when set, skips
#                 `cargo build --release -p tunneld`
#   SKIP_PWA_BUILD when set (to any non-empty value), skip `npm ci && npm
#                 run build` in pwa/ — used by the hermetic test suite
#                 (which doesn't shell out to npm); the provisioned
#                 vapid_pub.txt is still copied into pwa_dir so a
#                 previously-built pwa/dist (or a manually staged pwa_dir)
#                 keeps working
#
# A RELEASE file beside this script selects prebuilt mode, using the release's
# target/release binaries and pwa/dist without cargo or npm. A complete prefix
# (vapid_pub.txt, both configs and state-cp) selects update mode unless
# REPROVISION is set. Updates keep settings and identity, ignoring all
# provisioning and harness inputs.
#
#   There is no CP_PEER_CHECK variable any more. The control-plane socket's
#   peer check is ON unless tunneld.toml says cp_peer_check = false, and the
#   default lives in the binary rather than in a rendered config line. The
#   reason is the deploy bundle: it may carry binaries and static assets and
#   never a config file, so a protection this script had to write could never
#   reach a server the operator updates from their phone. See
#   `Config::resolved_peer_check` and the comment above cp_peer_check in
#   deploy/tunneld.toml.example.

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
# No default: see the WG_ENDPOINT validation below.
WG_ENDPOINT="${WG_ENDPOINT:-}"
# The /24 wg hands client addresses out of, derived from the interface address
# (WG_ADDR is the .1 host of subnet_base; default 10.7.0).
WG_SUBNET_BASE="${WG_ADDR%.*}"

# The preview handoff socket, held here as ONE value and substituted into both
# tunneld.toml and cp.toml below. tunneld binds it; tunel-cp, running as a
# different account, dials it with an open file descriptor. Two literals in the
# two templates would render fine and fail only at runtime, with the control
# plane dialling a path nothing binds and a phone shown nothing.
#
# Under state/ because that is the only directory tunneld.service grants with
# ReadWritePaths= (so tunneld cannot create a socket anywhere else under the
# prefix) and the only one made traversable by group tunel-link (so tunel-cp
# can reach it by name). Same reasoning, same directory, as cp.sock.
PREVIEW_SOCKET="$PREFIX/state/preview.sock"

# The account that owns the control plane. Everything privileged below installs
# tunel-cp into THIS account's user systemd manager, not the system one, so the
# operator's own manager owns the resident units it creates and no authorisation
# rule, system-bus grant, or root is involved in launching or stopping one.
# Under sudo the invoking user is the operator; unprivileged (DRY_RUN) it is
# whoever is running the script. It is validated before anything is
# provisioned or rendered, because the name is written into the updater's unit
# and a bad one would only fail later, on the first phone deploy. Whether the
# account exists on this host is checked in the privileged block below.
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
# Shared, checked additions only. Updates never render the operator's configs.
source "$SCRIPT_DIR/scripts/lib/config-keys.sh"

# Never run untrusted build tooling as root. `cargo build` executes each
# dependency's build.rs / proc-macros, and `npm ci` runs package lifecycle
# scripts — all with the invoking user's privileges. When this script is run as
# root it must therefore install only PREBUILT artifacts: require both
# TUNNELD_BIN (skips `cargo build`) and SKIP_PWA_BUILD (skips `npm ci`/build).
# Build as an unprivileged user first, then re-run as root with those set.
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

# The same rule tunel-updated applies to --operator: 1 to 32 characters of
# letters, digits, '.', '_' and '-', not starting with '-', never root.
# Checked before anything is provisioned or built, so a typo mints no
# identity material, and after the build-as-root refusal, which names the
# prebuilt-artifact route a root run needs first.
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

# --- 0. WG_ENDPOINT must be dialable from OUTSIDE the tunnel -----------------
# This is the address the phone's WireGuard client connects to before any
# tunnel exists, so it has to be a public/dyndns host (or static IP) plus the
# UDP port forwarded to this machine. HOST defaults to the wg address, which
# would make a derived "$HOST:51820" endpoint reachable only through the very
# tunnel it is meant to establish: install and enrollment would both succeed
# and the phone would simply never hand-shake. Fail here instead.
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

# --- 1. Resolve the tunneld binary ------------------------------------------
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

# tunel-updated is built into the same directory as tunneld above (whether
# by the `cargo build` just run or by a prebuilt TUNNELD_BIN's own sibling),
# so it needs no separate resolution step -- only this same pre-flight,
# checked HERE rather than where it is actually installed (deep in the
# privileged block below, alongside tunel-cp/tunel-resident). Section 2 next
# provisions a fresh CA, WireGuard key and VAPID key on a REPROVISION run,
# which is not reversible from a terminal: catching a missing binary after
# that point (as install_bin's own check would, on its own, if this were the
# first thing to notice) would leave the operator un-paired with an
# incomplete install and no way back to the identity that was just retired.
TUNEL_UPDATED_BIN="$(dirname "$TUNNELD_BIN")/tunel-updated"
if [ ! -x "$TUNEL_UPDATED_BIN" ]; then
    echo "error: tunel-updated binary not found/executable at $TUNEL_UPDATED_BIN" >&2
    exit 1
fi
# tunel-wg-helper is checked here for the same reason: it is installed at the
# end of the privileged block, after identity may have been reprovisioned.
TUNEL_WG_HELPER_BIN="$(dirname "$TUNNELD_BIN")/tunel-wg-helper"
if [ ! -x "$TUNEL_WG_HELPER_BIN" ]; then
    echo "error: tunel-wg-helper binary not found/executable at $TUNEL_WG_HELPER_BIN" >&2
    exit 1
fi

# tunel-sandbox is checked here for the same reason: it is installed at the
# start of section 5, after identity may have been reprovisioned.
TUNEL_SANDBOX_BIN="$(dirname "$TUNNELD_BIN")/tunel-sandbox"
if [ ! -x "$TUNEL_SANDBOX_BIN" ]; then
    echo "error: tunel-sandbox binary not found/executable at $TUNEL_SANDBOX_BIN" >&2
    exit 1
fi

# --- 2. Provision CA / TLS / wg / VAPID material -----------------------------
# `tunneld provision` overwrites whatever is already in the prefix, but the
# live wg interface keeps the PrivateKey written into /etc/wireguard/wg0.conf
# on the first install (that file is never rewritten below once it exists).
# Re-provisioning over an installed host would therefore leave tunneld.toml's
# wg.server_pub — and every subsequently issued wg-enroll QR — advertising a
# public key the interface no longer holds, and every tunnel, old and new,
# would silently fail to hand-shake. So keep the existing identity by default.
#
# The sentinel is vapid_pub.txt: the LAST of the eight files `tunneld
# provision` writes (see the write_secret/write calls in
# crates/tunneld/src/main.rs). Using an earlier one would treat a provision
# interrupted partway through as complete, leaving a half-written prefix that
# every later run "preserves" and then fails on (e.g. a missing
# wg_server.pub below).
if [ "$MODE" = update ]; then
    echo "-- preserving the existing server identity"
    ensure_config_keys "$PREFIX" "$PREVIEW_SOCKET"
elif [ -f "$PREFIX/vapid_pub.txt" ] && [ -z "${REPROVISION:-}" ]; then
    echo "-- $PREFIX already provisioned: preserving the existing server identity"
    echo "   (CA, TLS cert, wg server key, VAPID key kept as-is. Set REPROVISION=1"
    echo "    to regenerate them, which retires every existing enrollment)"

    # The preserved tls.crt is NOT regenerated here, so if HOST has drifted
    # since the cert was issued, ws_url_hint below gets rendered with the new
    # host while the cert's SAN still names the old one — the phone's TLS
    # validation then fails at pairing with nothing else pointing at the
    # cause. Warn now, but only on a best-effort basis: if openssl is
    # missing or the cert can't be parsed, skip the comparison silently
    # rather than failing the install over a diagnostic.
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

# --- 2b. Build the PWA and stage it into pwa_dir -----------------------------
# Build the PWA (needs node/npm — documented build dep).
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
# The SW fetches /vapid-pub.txt: place the provisioned public key in pwa_dir.
cp "$PREFIX/vapid_pub.txt" "$PREFIX/pwa/vapid-pub.txt"

# --- 3. Render tunneld.toml --------------------------------------------------
# card_socket is turned ON unconditionally: it is what makes phone-approved
# deploys work at all, and its own doc comment already states its
# authentication (the socket's file mode) does not depend on this daemon's
# identity.
#
# Nothing is rendered for cp_peer_check, deliberately. The check is on unless
# the config says `cp_peer_check = false`, and that default is compiled into
# the daemon rather than written here — a bundle carries no config file, so a
# line this script writes is a line a phone-updated server never gets. The
# example file leaves the key commented out, which is the shape that means
# "on at the default".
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

# --- 4. Render tunneld.service -----------------------------------------------
echo "-- rendering $PREFIX/tunneld.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    "$SCRIPT_DIR/deploy/tunneld.service" \
    > "$PREFIX/tunneld.service"

# --- 4a. Render tunel-updated.service -----------------------------------------
# Unconditional (like every render above), so the dry-run test can inspect
# it without any privileged step running. See deploy/tunel-updated.service's
# own comment: it takes no config file, only the flags substituted here.
echo "-- rendering $PREFIX/tunel-updated.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    -e "s#__OPERATOR__#${OPERATOR}#g" \
    "$SCRIPT_DIR/deploy/tunel-updated.service" \
    > "$PREFIX/tunel-updated.service"

# --- 4b. Install the wg0 firewall script + render its systemd unit ----------
# Restricts the control/PWA TCP ports (8080/8443/9443) and the app ports
# (8600-8799) to wg0 as defense in depth; rendering itself needs no privilege,
# so it happens unconditionally.
echo "-- installing $PREFIX/wg0-firewall.sh"
install -m 755 "$SCRIPT_DIR/deploy/wg0-firewall.sh" "$PREFIX/wg0-firewall.sh"
echo "-- rendering $PREFIX/wg0-firewall.service"
sed \
    -e "s#__PREFIX__#${PREFIX}#g" \
    "$SCRIPT_DIR/deploy/wg0-firewall.service" \
    > "$PREFIX/wg0-firewall.service"

# --- 4c. Render the control plane's config and unit --------------------------
# Unconditional (like the renders above) so the dry-run test can inspect the
# rendered files without any privileged step running.
# A resident runs as a systemd user unit, whose PATH does not include
# ~/.local/bin and, under lingering, is not inherited from any login shell at
# all. A bare command name therefore does not resolve there even though it
# resolves perfectly for whoever runs this script, and the failure is
# invisible: systemd-run still succeeds, so a resident starts, and only the
# shim inside it dies. Resolved here, once, to an absolute path.
if [ "$MODE" = first-install ]; then
if [ -z "${CLAUDE_BIN:-}" ]; then
    # Looked up as the operator rather than as root: the harness is normally
    # installed per-user, and this script usually runs under sudo, where root's
    # PATH is not where it will be found.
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

# The second harness, resolved the same way and for the same reason: a bare
# name does not resolve in a resident's unit, so a config left saying "codex"
# produces a Codex resident that appears to start and dies immediately.
#
# Either harness is enough. An absent binary leaves its shipped default alone.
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

# BROWSE_ROOT is what lets a paired phone start a resident. Unset leaves the
# key commented out in the template, which reads as "no browsing" rather than
# as a default root — see deploy/cp.toml.example.
#
# A value containing the sed delimiter would silently corrupt the substitution
# into a config that means something else, so it fails loudly instead.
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

# --- 5. The sandbox, then the privileged steps (skipped under DRY_RUN) ------
# Residents and apps start through tunel-sandbox, so it and its AppArmor
# profile go in before anything is restarted, and a failure ends the install
# here. Under DRY_RUN the helper renders the profile and prints what it would
# run, and installs nothing.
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
    # The operator has to be a real, non-root account: the control plane runs
    # as it, and so does every resident. Root would mean AI models running as
    # root, against /root/.claude — a path that holds neither the credential
    # nor the transcripts `--resume` reads, so it would not even work.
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

    # `install SRC DST` aborts with "are the same file" when the two resolve to
    # one inode, which is exactly what a re-run with TUNNELD_BIN pointing at the
    # already-installed binary does — and under `set -e` that ends the install
    # partway through. Compare inodes first, and just re-assert the mode.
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

    # tunneld and the control plane are deliberately separate unprivileged
    # accounts, so that compromising one never hands over the other's state —
    # but they still have to talk, over $PREFIX/state/cp.sock (tunneld binds
    # it, the control plane dials it). `tunel-link` exists for exactly that one
    # channel and nothing else: the tunneld user and the operator join it, and
    # it is the group $PREFIX/state is chmod'd to below. Nothing else on the box
    # should ever be added to this group.
    echo "-- creating tunel-link group (if missing)"
    if ! getent group tunel-link >/dev/null 2>&1; then
        groupadd --system tunel-link
    fi
    usermod -aG tunel-link tunneld
    usermod -aG tunel-link "$OPERATOR"

    # Ownership model. $PREFIX stays root-owned and non-writable by the
    # tunneld user, so a compromised daemon can never replace a file that a
    # root systemd unit executes or reads (dyndns-update.sh, dyndns-update.env,
    # the unit files). The daemon gets exactly one writable
    # directory, $PREFIX/state (0710), holding only material it creates/
    # rewrites at runtime and that nothing root executes (keys.json,
    # registry.json, cp.sock). Ownership is set with explicit chown/chmod
    # (idempotent, safe to re-run) rather than `install SRC DST` with
    # SRC == DST, which GNU install rejects as "are the same file".
    chown root:root "$PREFIX"
    chmod 755 "$PREFIX"

    # The one daemon-writable location. Created 0710 owner tunneld, group
    # tunel-link: tunneld (the owner) keeps full read/write/execute, and
    # nobody else can read or write anything here — including tunel-cp.
    # Group `tunel-link` gets EXECUTE ONLY, no read: that's enough to
    # traverse into the directory and open a path already known by name
    # (state/cp.sock, once tunneld chmods that socket to the group after
    # bind — see crates/tunneld/src/app.rs), but not enough to list the
    # directory and discover keys.json or registry.json exist, let alone
    # read them. Do not "tidy" this to 0700 or 0750: 0700 breaks the one
    # channel the control plane needs, and 0750 (group read) hands tunel-cp
    # the ability to enumerate and stat every file tunneld writes here, far
    # more than the one socket it actually needs.
    install -d -m 710 -o tunneld -g tunel-link "$PREFIX/state"

    # Private keys the DAEMON must read: chown to tunneld, keep 0600.
    for key in tls.key vapid.pem; do
        if [ -f "$PREFIX/$key" ]; then
            chown tunneld:tunneld "$PREFIX/$key"
            chmod 600 "$PREFIX/$key"
        fi
    done
    # Private keys only ROOT uses (provision / wg-quick): stay root:root 0600,
    # unreadable by the daemon.
    for key in ca.key wg_server.key; do
        if [ -f "$PREFIX/$key" ]; then
            chown root:root "$PREFIX/$key"
            chmod 600 "$PREFIX/$key"
        fi
    done
    # Public material the daemon serves (CA cert, TLS cert, wg pubkey): world-
    # readable, root-owned so the daemon can't rewrite what it serves.
    for pub in ca.crt tls.crt wg_server.pub vapid_pub.txt; do
        [ -f "$PREFIX/$pub" ] && chmod 644 "$PREFIX/$pub"
    done

    if [ "$MODE" = first-install ]; then
    echo "-- creating wg interface (wg0)"
    if command -v wg-quick >/dev/null 2>&1; then
        WG_PRIV="$(cat "$PREFIX/wg_server.key")"
        WG_CONF="/etc/wireguard/wg0.conf"
        mkdir -p /etc/wireguard
        # Under REPROVISION the server key has just been regenerated, so the
        # existing wg0.conf holds a PrivateKey the rest of the install no
        # longer agrees with: tunneld.toml and every wg-enroll QR would
        # advertise a public key the interface does not hold, and nothing
        # would hand-shake. Rewrite it rather than warning, since leaving the
        # operator to do it by hand fails silently when they don't.
        #
        # The existing [Peer] blocks are deliberately dropped: every enrolled
        # client config pins the OLD server public key, so those peers cannot
        # hand-shake either way. Keeping them would only squat the low
        # addresses and push re-enrolled devices further up the subnet. The
        # previous file is kept alongside so a mistaken REPROVISION is
        # recoverable.
        if [ -f "$WG_CONF" ] && [ -n "${REPROVISION:-}" ]; then
            WG_CONF_BAK="$WG_CONF.superseded-$(date +%Y%m%d%H%M%S)"
            echo "-- rewriting $WG_CONF for the regenerated server key"
            echo "   (previous file kept at $WG_CONF_BAK. Every device must re-enroll)"
            cp -a "$WG_CONF" "$WG_CONF_BAK"
            # Take the interface down under the OLD config first — bringing it
            # up again below is what loads the new key. `wg-quick down` is
            # tried first because it also tears down the routes it added; the
            # fallback covers an interface raised by hand with `ip link add`.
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
    # Re-running the installer over a live deployment replaces the binary and
    # widens the group, but a running tunneld keeps the old code and the old
    # socket ownership: it bound cp.sock before the group existed, so the
    # control plane silently cannot reach it and neither half reports anything
    # beyond a connect error in the other's journal. `try-restart` picks the
    # new binary up; it does nothing when the unit is not running, which is why
    # `start` follows rather than `enable --now` preceding (that would start the
    # daemon and then immediately restart it on every first install).
    systemctl try-restart tunneld.service
    systemctl start tunneld.service

    # tunel-updated: a second, independent root system unit. Its state and
    # runtime directories are NOT created here — they come from the unit's
    # own StateDirectory=/RuntimeDirectory= (systemd creates
    # /var/lib/tunel-updated at 0700 and /run/tunel-updated at its default
    # 0755 the first time the unit starts). Creating either by hand here
    # would risk exactly the regression deploy/tunel-updated.service's own
    # comment warns against: a 0700 /run/tunel-updated would block both
    # tunneld's and the operator's traversal to card.sock/stage.sock, and
    # because installation is otherwise dry-run tested only, the failure
    # would surface solely at the desk with nothing pointing at the cause.
    echo "-- installing tunel-updated's systemd unit"
    install -m 644 "$PREFIX/tunel-updated.service" /etc/systemd/system/tunel-updated.service
    systemctl daemon-reload
    systemctl enable tunel-updated.service
    # Same reasoning as tunneld's own try-restart/start pair above: pick up a
    # replaced binary on a re-install, without restarting-then-restarting on
    # a first install.
    systemctl try-restart tunel-updated.service
    systemctl start tunel-updated.service

    # tunel-wg-helper: the root process that removes a WireGuard peer when a
    # phone removes a device. scripts/install-wg-helper.sh is the one installer
    # (also run alone to upgrade it). A failure here does not undo the install
    # above: everything else works without the helper, and the retry is printed.
    echo "-- installing tunel-wg-helper"
    if ! PREFIX="$PREFIX" BIN_DIR=/usr/local/bin SRC="$TUNEL_WG_HELPER_BIN" \
            "$SCRIPT_DIR/scripts/install-wg-helper.sh"; then
        WG_HELPER_OK=0
        echo "warning: tunel-wg-helper was not installed, so removing a device from a phone" >&2
        echo "         will not work yet. Retry with: sudo PREFIX=$PREFIX /usr/local/share/tunel/scripts/install-wg-helper.sh" >&2
    fi

    # The control plane's own state (registry-residents.json, the trace store,
    # adapter.sock) — owned by the operator alone at 0700, mirroring the tunneld
    # state directory above: each daemon gets exactly one writable directory and
    # nothing else under $PREFIX is touched. It must be operator-owned rather
    # than owned by a system account, because the operator CLI (`tunel-cp start
    # / stop / tail / handoff / resume`) opens this same registry and store from
    # a terminal: a directory readable only by a nologin service account would
    # fail every one of those commands with EACCES, and running them under sudo
    # would put residents in root's manager against /root/.claude.
    install -d -m 700 -o "$OPERATOR" -g "$OPERATOR_GROUP" "$PREFIX/state-cp"

    echo "-- installing the control plane"
    install_bin "$(dirname "$TUNNELD_BIN")/tunel-cp" /usr/local/bin/tunel-cp
    install_bin "$(dirname "$TUNNELD_BIN")/tunel-resident" /usr/local/bin/tunel-resident

    # tunel-cp is a USER unit in the operator's own manager. There is no polkit
    # rule and no system-bus grant to install alongside it: a resident is a
    # transient unit in that same manager, which the operator already owns
    # outright, so launching and stopping one need no authorisation at all. The
    # rejected alternative was authorising StartTransientUnit on the SYSTEM
    # manager for a service account — that cannot be scoped, because every
    # property of a transient unit is chosen by its caller, so a grant to create
    # `resident-*` units is a grant to create one with User=root and any
    # ExecStart. A unit-name prefix bounds actions on units that already exist;
    # it bounds nothing about a unit being created.
    # An earlier deployment installed the control plane as a SYSTEM unit under a
    # service account, with a polkit rule granting it unit management. Both have
    # to go, not merely be superseded: the old unit would keep running and
    # contend with the new one for the same registry, trace store and adapter
    # socket, and the rule would leave a systemd grant in place that nothing
    # uses any more.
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
    # Created only when absent, never re-moded: `install -d` on an existing
    # directory applies -m to it, and ~/.config is commonly 0700 — widening the
    # operator's own config directory to 0755 as a side effect of installing a
    # unit file would be a permission regression this script has no business
    # making.
    for d in "$OPERATOR_HOME/.config" "$OPERATOR_HOME/.config/systemd" "$OPERATOR_UNIT_DIR"; do
        [ -d "$d" ] || install -d -m 755 -o "$OPERATOR" -g "$OPERATOR_GROUP" "$d"
    done
    install -m 644 -o "$OPERATOR" -g "$OPERATOR_GROUP" \
        "$PREFIX/tunel-cp.service" "$OPERATOR_UNIT_DIR/tunel-cp.service"

    # A user manager exists only while that account has a login session, so
    # without lingering the control plane would stop the moment the operator
    # logs out and would not come back on boot — taking every resident's watch
    # and stop path with it.
    echo "-- enabling linger for $OPERATOR (its user manager must outlive logout)"
    loginctl enable-linger "$OPERATOR"

    # `systemctl --user` finds the manager through XDG_RUNTIME_DIR, which
    # `runuser` does not set; and /run/user/<uid> only appears once the manager
    # the linger just requested has actually started.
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
        # `enable --now` does not restart a unit that is already running, so on
        # a re-install over a live deployment the old binary would keep serving.
        runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
            systemctl --user try-restart tunel-cp.service
        # Supplementary groups are fixed when a process starts, and the user
        # manager is the parent of everything it launches. If it was already
        # running before `usermod -aG tunel-link` above, restarting the service
        # is not enough — the manager itself has to go. Reported rather than
        # done, because terminating the operator's manager also kills their
        # desktop session's user services.
        if ! runuser -u "$OPERATOR" -- env "XDG_RUNTIME_DIR=$OPERATOR_RUNTIME_DIR" \
             systemctl --user show tunel-cp.service --property=ActiveState --value \
             2>/dev/null | grep -q '^active$'; then
            echo "warning: tunel-cp.service is not active for $OPERATOR." >&2
            echo "         Check its journal:" >&2
            echo "           journalctl --user -u tunel-cp.service -n 30" >&2
        fi
        # Being active is not being connected. A manager that predates the
        # group above launches a control plane that starts perfectly and then
        # retries forever, unable to open cp.sock -- active the whole time. So
        # the group is checked where it is actually fixed: on the running
        # manager, whose supplementary groups were set when it started and
        # cannot change while it lives.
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

# Keep the installed helpers beside their binaries. Copy without preserving
# source ownership: this tree is subsequently executed by root via sudo.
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

# Written last, after every part and the manager-group check has completed.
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

# --- 6. Next manual steps -----------------------------------------------------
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

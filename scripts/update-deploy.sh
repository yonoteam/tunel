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

# The phone-approved updater's state directory (its --store, the unit's
# StateDirectory). While watchdog.json is there, a phone deploy is still
# waiting for a device to confirm it, and the updater holds the only copy of
# the build it will restore if none does. Installing over it now would be
# undone by that rollback, and would leave the copy describing a build that
# is no longer the one before this. Checked first, before anything is touched,
# in every mode. The window between this check and the install below is a race
# the design accepts at one operator.
UPDATER_STORE="${UPDATER_STORE:-/var/lib/tunel-updated}"
if [ -e "$UPDATER_STORE/watchdog.json" ]; then
    echo "REFUSING: a phone-approved deploy is still being checked ($UPDATER_STORE/watchdog.json exists). The updater restores the previous build if no device confirms the new one, which would undo this update. Wait for the result on the phone (at most five minutes after the restart), then run this again." >&2
    exit 1
fi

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

# True when `key` is set at the file's ROOT table -- before the first
# `[table]` header, which is the only place a top-level field is read from.
#
# A bare `grep key` cannot answer this. A key below a table header is still in
# the file's bytes and still matches a grep, and it is a different key
# (`wg.<key>`) that no daemon ever reads. Scanning from the top and stopping
# at the first line that begins a table is what tells those two apart.
#
# Deliberately not a TOML parse: this script may run on a host with no
# toml-capable tool installed, and the two files it edits are flat configs
# whose table headers all start in column one. The authoritative check on the
# property is the Rust test, which parses.
top_level_key_present() {
    local file="$1" key="$2"
    awk -v key="$key" '
        /^[ \t]*\[/ { exit }
        $0 ~ "^[ \t]*" key "[ \t]*=" { found = 1; exit }
        END { exit(found ? 0 : 1) }
    ' "$file"
}

backup_config() {
    local file="$1"
    cp -a "$file" "$file.bak-$(date +%Y%m%d-%H%M%S)" ||
        die "could not back up $file; refusing to edit a file that cannot be restored"
}

# Inserts a top-level TOML key above the [wg] table header, then CHECKS that
# it landed there.
#
# NOT an append. In TOML a [table] header captures every key that follows it
# until the next header, so a top-level key written at the end of
# tunneld.toml is parsed as wg.<key> and the daemon refuses the whole file
# (deny_unknown_fields) -- an update that takes the tunnel down. Anchors on
# the WireGuard banner comment when it is there, so the key does not land
# under a heading that says the opposite of what it is; falls back to the
# [wg] line itself.
#
# Every step is checked, and the result is verified rather than announced.
# There is no `set -e` here, so an awk that matched no anchor, an unwritable
# prefix, or a failed `mv` would each leave the file untouched while the
# caller went on to print "added" -- a key that reaches no daemon, reported as
# a success, which is the exact failure this whole change exists to prevent.
# Nothing downstream would catch it either: the restart at the bottom of this
# script succeeds perfectly well over a config missing an optional key.
insert_top_level() {
    local file="$1" key="$2" line="$3"
    local tmp="$file.tmp.$$"
    local anchor
    if grep -qE '^# --- WireGuard params' "$file"; then
        anchor='/^# --- WireGuard params/'
    elif grep -qE '^\[wg\]' "$file"; then
        anchor='/^\[wg\]/'
    else
        die "$file carries neither the WireGuard banner nor a [wg] header, so there is no anchor to insert $key above. Appending it would put it inside whatever table comes last, where no daemon reads it. Add the key by hand, above the first table header."
    fi
    awk -v ins="$line" "$anchor"' && !done { print ins; print ""; done=1 } { print }' \
        "$file" > "$tmp" ||
        die "could not write $tmp while inserting $key into $file"
    mv "$tmp" "$file" || die "could not move $tmp over $file"
    top_level_key_present "$file" "$key" ||
        die "$key is not at the top level of $file after inserting it. The file has been left as the insert produced it; the previous contents are in $file.bak-*."
}

# Preflight the one edit that can have no valid answer, BEFORE anything is
# written. `insert_top_level` refuses a tunneld.toml it cannot anchor in, but
# by the time it runs cp.toml has already been edited -- a run that leaves the
# control plane naming a socket the tunnel was never told to bind is a
# half-applied update, and the operator has to reason about which half.
# Checking here makes the refusal total: nothing has been touched yet.
if ! top_level_key_present "$PREFIX/tunneld.toml" preview_socket; then
    grep -qE '^# --- WireGuard params|^\[wg\]' "$PREFIX/tunneld.toml" ||
        die "$PREFIX/tunneld.toml needs preview_socket and carries neither the WireGuard banner nor a [wg] header, so there is no anchor to insert it above. Appending it would put it inside whatever table comes last, where no daemon reads it. Nothing has been changed. Add the key by hand, above the first table header, then re-run."
fi

# The sandbox goes in first, before the new tunel-cp is on disk and long before
# anything is restarted: the new tunel-cp starts every resident and app through
# it, and a failure here must leave the running daemons and their binaries as
# they were.
if [ -n "${DRY_RUN:-}" ]; then
    OPERATOR="$OPERATOR" PREFIX="$PREFIX" DRY_RUN=1 "$ROOT/scripts/install-sandbox.sh" ||
        die "the sandbox could not be installed. Nothing has been restarted."
else
    EXPECTED_INTERFACE="$("$ROOT/target/release/tunel-cp" sandbox-interface)" ||
        die "the built tunel-cp does not answer sandbox-interface; rebuild it. Nothing has been changed."
    OPERATOR="$OPERATOR" SRC="$ROOT/target/release/tunel-sandbox" EXPECTED_INTERFACE="$EXPECTED_INTERFACE" \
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

echo
echo "== control-plane config =="
# The browsable root gates both the browse and launch frame kinds: with the key
# absent, `load()` reads None and both refuse. This install predates the key, so
# add it. Idempotent — an existing setting is left exactly as the operator set
# it rather than silently rewritten.
if grep -qE '^[[:space:]]*browse_root[[:space:]]*=' "$PREFIX/cp.toml"; then
    echo "   browse_root already set, left alone:"
    grep -E '^[[:space:]]*browse_root[[:space:]]*=' "$PREFIX/cp.toml" | sed 's/^/     /'
elif grep -qE '^[[:space:]]*#[[:space:]]*browse_root[[:space:]]*=' "$PREFIX/cp.toml"; then
    echo "   browse_root documented but not set, left alone"
else
    backup_config "$PREFIX/cp.toml"
    cat >> "$PREFIX/cp.toml" <<'TOML'

# The one directory tree a paired phone may browse and launch a resident into.
#
# With no value here, `load()` reads `None` and both the `browse` and `launch`
# frame kinds refuse, so a deployment that has not chosen a root cannot be
# launched into from a phone at all.
#
# Everything below the root is reachable: a resident can be started in any
# directory under it, and one created under it. The control plane canonicalises
# every path a device sends and refuses anything resolving outside, so a symlink
# pointing out is a refusal rather than an escape.
#
# Left commented out: launching from the phone stays off until the operator
# sets a directory that exists on this machine.
# browse_root = "/home/you/Programs"
TOML
    grep -qE '^# browse_root = ' "$PREFIX/cp.toml" ||
        die "the browse_root example is missing from $PREFIX/cp.toml after appending it"
    echo "   browse_root added commented out; set it to enable launching from the phone (previous file kept as cp.toml.bak-*)"
fi

# The preview socket, written explicitly rather than left to be derived. Both
# daemons fall back to the sibling of the control-plane socket they already
# name, which is exactly the value written below -- so this is no longer what
# stands between a server and a working preview. It is written anyway, because
# a key in the file is a path an operator can read, grep and move, and a
# derivation is a path they have to know the rule for. Idempotent, and an
# operator who moved the socket keeps their value.
#
# cp.toml carries no [table] header, so appending is a top-level key here --
# unlike tunneld.toml below, where it would not be.
if grep -qE '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/cp.toml"; then
    echo "   preview_socket already set, left alone:"
    grep -E '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/cp.toml" | sed 's/^/     /'
else
    backup_config "$PREFIX/cp.toml"
    cat >> "$PREFIX/cp.toml" <<TOML

# Unix socket tunneld binds to receive a preview's open file descriptor. The
# control plane opens the file the phone asked for and passes the descriptor
# across with SCM_RIGHTS: tunneld runs as its own system user under
# ProtectHome=true and cannot open a resident's working directory itself.
#
# Must match tunneld.toml's own preview_socket exactly.
preview_socket = "$PREVIEW_SOCKET"
TOML
    top_level_key_present "$PREFIX/cp.toml" preview_socket ||
        die "preview_socket is not at the top level of $PREFIX/cp.toml after appending it. cp.toml carries no [table] header today; if one has been added, this append landed inside it and the key must go above it instead."
    echo "   preview_socket added as $PREVIEW_SOCKET (previous file kept as cp.toml.bak-*)"
fi

echo
echo "== tunnel config =="
# The other half of the pair. tunneld binds this socket at startup, so the key
# has to be in its config before the restart at the bottom of this script --
# and it has to be a TOP-LEVEL key, which is why this inserts above [wg]
# rather than appending. Idempotent, and an existing value is left alone.
if grep -qE '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/tunneld.toml"; then
    echo "   preview_socket already set, left alone:"
    grep -E '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/tunneld.toml" | sed 's/^/     /'
else
    backup_config "$PREFIX/tunneld.toml"
    insert_top_level "$PREFIX/tunneld.toml" preview_socket "preview_socket = \"$PREVIEW_SOCKET\""
    echo "   preview_socket added as $PREVIEW_SOCKET (previous file kept as tunneld.toml.bak-*)"
fi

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

#!/usr/bin/env bash
# Shared config-key steps for the desk deploy and installer.

config_keys_die() {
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
        config_keys_die "could not back up $file; refusing to edit a file that cannot be restored"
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
        config_keys_die "$file carries neither the WireGuard banner nor a [wg] header, so there is no anchor to insert $key above. Appending it would put it inside whatever table comes last, where no daemon reads it. Add the key by hand, above the first table header."
    fi
    awk -v ins="$line" "$anchor"' && !done { print ins; print ""; done=1 } { print }' \
        "$file" > "$tmp" ||
        config_keys_die "could not write $tmp while inserting $key into $file"
    mv "$tmp" "$file" || config_keys_die "could not move $tmp over $file"
    top_level_key_present "$file" "$key" ||
        config_keys_die "$key is not at the top level of $file after inserting it. The file has been left as the insert produced it; the previous contents are in $file.bak-*."
}

# The phone-approved updater's state directory (its --store, the unit's
# StateDirectory). While watchdog.json is there, a phone deploy is still
# waiting for a device to confirm it, and the updater holds the only copy of
# the build it will restore if none does. Installing over it now would be
# undone by that rollback, and would leave the copy describing a build that
# is no longer the one before this. Checked first, before anything is touched,
# in every mode. The window between this check and the install below is a race
# the design accepts at one operator.
refuse_if_deploy_pending() {
    local UPDATER_STORE="$1"
    if [ -e "$UPDATER_STORE/watchdog.json" ]; then
        config_keys_die "a phone-approved deploy is still being checked ($UPDATER_STORE/watchdog.json exists). The updater restores the previous build if no device confirms the new one, which would undo this update. Wait for the result on the phone (at most five minutes after the restart), then run this again."
    fi
}

# Preflight the one edit that can have no valid answer, BEFORE anything is
# written. `insert_top_level` refuses a tunneld.toml it cannot anchor in, but
# by the time it runs cp.toml has already been edited -- a run that leaves the
# control plane naming a socket the tunnel was never told to bind is a
# half-applied update, and the operator has to reason about which half.
# Checking here makes the refusal total: nothing has been touched yet.
config_keys_preflight() {
    local PREFIX="$1"
    if ! top_level_key_present "$PREFIX/tunneld.toml" preview_socket; then
        grep -qE '^# --- WireGuard params|^\[wg\]' "$PREFIX/tunneld.toml" ||
            config_keys_die "$PREFIX/tunneld.toml needs preview_socket and carries neither the WireGuard banner nor a [wg] header, so there is no anchor to insert it above. Appending it would put it inside whatever table comes last, where no daemon reads it. Nothing has been changed. Add the key by hand, above the first table header, then re-run."
    fi
}

ensure_config_keys() {
    local PREFIX="$1" PREVIEW_SOCKET="$2"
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
            config_keys_die "the browse_root example is missing from $PREFIX/cp.toml after appending it"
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
            config_keys_die "preview_socket is not at the top level of $PREFIX/cp.toml after appending it. cp.toml carries no [table] header today; if one has been added, this append landed inside it and the key must go above it instead."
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
}

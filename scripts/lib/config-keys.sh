#!/usr/bin/env bash
# Shared by the desk deploy and installer.

config_keys_die() {
    echo "REFUSING: $*" >&2
    exit 1
}

# A grep would also match a key inside a table, such as `wg.<key>`, which
# cannot configure a top-level daemon field. Stop at the first table header.
# These flat configs need no TOML tool on the host. Rust tests parse the
# result to verify placement. Insertion assumes table headers start in column one.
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

# Appending after [wg] creates `wg.<key>`, which deny_unknown_fields rejects,
# taking down the tunnel. Insert before the WireGuard banner when present
# so the top-level key also stays outside that heading, otherwise before [wg].
# Without `set -e`, failed writes or moves could be reported as successful.
# Check each operation and verify placement: a missing anchor can leave awk
# successful without inserting anything, and a restart accepts a config
# missing an optional key.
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

# The argument is the updater's --store (the unit's StateDirectory).
# While watchdog.json exists, rollback may restore the saved build over a
# desk update. That saved build would no longer represent the immediately
# preceding installation. Check before writes in every mode. The interval
# between this check and installation remains a race accepted for one operator.
refuse_if_deploy_pending() {
    local UPDATER_STORE="$1"
    if [ -e "$UPDATER_STORE/watchdog.json" ]; then
        config_keys_die "a phone-approved deploy is still being checked ($UPDATER_STORE/watchdog.json exists). The updater restores the previous build if no device confirms the new one, which would undo this update. Wait for the result on the phone (at most five minutes after the restart), then run this again."
    fi
}

# Check the insertion anchor before cp.toml is edited. Otherwise a refusal
# from insert_top_level could leave cp.toml naming a preview socket that
# tunneld.toml does not name, producing a partially applied update.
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
    # Without browse_root, `load()` reads None and browse and launch refuse.
    # Add only a commented example when neither a value nor an example exists.
    # Accept disabled browse and launch until the accessible directory tree is
    # explicitly configured. Installation must not choose which tree the phone may access.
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

    # Both daemons can derive a preview socket beside the control-plane socket.
    # Default installer paths match that derivation.
    # Write the path explicitly so operators can inspect and change it without
    # knowing that derivation. Preserve any path the operator already configured.
    #
    # Appending is safe in cp.toml because it has no table headers. The same
    # operation in tunneld.toml would put the key inside [wg].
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
    # Keep the explicit listener path consistent with the control-plane path
    # before restarting tunneld. Insert above [wg] to make it a top-level key.
    # Preserve an existing value.
    if grep -qE '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/tunneld.toml"; then
        echo "   preview_socket already set, left alone:"
        grep -E '^[[:space:]]*preview_socket[[:space:]]*=' "$PREFIX/tunneld.toml" | sed 's/^/     /'
    else
        backup_config "$PREFIX/tunneld.toml"
        insert_top_level "$PREFIX/tunneld.toml" preview_socket "preview_socket = \"$PREVIEW_SOCKET\""
        echo "   preview_socket added as $PREVIEW_SOCKET (previous file kept as tunneld.toml.bak-*)"
    fi
}

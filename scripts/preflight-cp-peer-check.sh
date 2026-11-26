#!/usr/bin/env bash
# Check whether tunneld's peer check would accept the running control plane.
#
# The daemon enables the check unless tunneld.toml sets `cp_peer_check = false`.
# Deploying that default needs no config edit. Check before deploying: a
# mismatch refuses every cp.sock connection, disconnects the phone from the
# control plane, and sends no refusal explaining why.
#
# Match `cgroup_names_unit` in crates/tunneld/src/cplink.rs:
# the unit name must appear as a whole `/`-separated segment of a line of
# /proc/<pid>/cgroup, after the last colon. Segment equality, never substring
# containment. The segment `resident-tunel-cp.service-x.service` names a
# different unit despite containing the required name.
#
#   scripts/preflight-cp-peer-check.sh                  # the default unit
#   scripts/preflight-cp-peer-check.sh some-other.service
#
# Needs no root and changes nothing. Exit 0 if the running control plane would
# be accepted, 1 if refused, or 2 if its cgroup could not be checked. An
# unknown result must not be treated as either acceptance or refusal.
set -euo pipefail

# Preserve an explicitly empty argument so the guard rejects it. Using
# `${1:-...}` would silently substitute the default. An empty unit would
# match the leading empty segment of every cgroup path and accept every peer.
UNIT="${1-tunel-cp.service}"

if [ -z "$UNIT" ]; then
    echo "!! an empty unit name matches every peer and is refused at config load" >&2
    exit 2
fi

echo "-- unit to require: $UNIT"

# Query MainPID in the operator's user manager. A pgrep pattern could also
# match this script, an editor's command line, or a stale process.
pid="$(systemctl --user show -p MainPID --value tunel-cp.service 2>/dev/null || true)"
if [ -z "$pid" ] || [ "$pid" = "0" ]; then
    echo "?? tunel-cp.service is not running in this user manager, so there is no"
    echo "   peer to test. Start it and run this again — an unanswered question is"
    echo "   not a passing one."
    exit 2
fi
echo "-- tunel-cp.service MainPID: $pid"

if [ ! -r "/proc/$pid/cgroup" ]; then
    echo "?? /proc/$pid/cgroup is not readable from this account, so the answer is"
    echo "   unknown. Run this as the user that owns the control plane."
    exit 2
fi

cgroup="$(cat "/proc/$pid/cgroup")"
echo "-- its cgroup:"
printf '%s\n' "$cgroup" | sed 's/^/     /'

# Keep segment equality consistent with cgroup_names_unit.
if printf '%s\n' "$cgroup" | awk -v unit="$UNIT" '
    {
        path = $0
        n = index(path, ":")
        while (n > 0) { path = substr(path, n + 1); n = index(path, ":") }
        c = split(path, seg, "/")
        for (i = 1; i <= c; i++) if (seg[i] == unit) { found = 1 }
    }
    END { exit(found ? 0 : 1) }
'; then
    echo
    echo "PASS  tunneld would accept this control plane with cp_peer_check = \"$UNIT\"."
    echo "      Nothing to write: leaving the key out of tunneld.toml is what asks"
    echo "      for the default."
    exit 0
fi

echo
echo "FAIL  tunneld would REFUSE this control plane with cp_peer_check = \"$UNIT\"."
echo "      Deploying a build that enforces it would take the tunnel's control"
echo "      plane down. Either correct the unit this control plane runs under, or"
echo "      write this line at the TOP LEVEL of tunneld.toml, above the [wg]"
echo "      table header (below it, TOML reads the key as wg.cp_peer_check and"
echo "      the daemon refuses to load):"
echo
echo "          cp_peer_check = false"
exit 1

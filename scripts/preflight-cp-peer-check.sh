#!/usr/bin/env bash
# Would this machine's tunneld accept its own control plane once the peer
# check is enforced?
#
# The check is on unless tunneld.toml says `cp_peer_check = false`, so a
# server updated to a build carrying that default starts enforcing it without
# anyone editing a config file. A wrong answer is not subtle: every connection
# on cp.sock is refused, the phone loses the control plane, and there is no
# refusal shape on the wire that would say why. So the answer is worth having
# BEFORE the deploy, not after.
#
# This reproduces `cgroup_names_unit` (crates/tunneld/src/cplink.rs) exactly:
# the unit name must appear as a whole `/`-separated segment of a line of
# /proc/<pid>/cgroup, after the last colon. Segment equality, never substring
# containment — `resident-tunel-cp.service-x.service` contains the unit name
# and names a different unit.
#
#   scripts/preflight-cp-peer-check.sh                  # the default unit
#   scripts/preflight-cp-peer-check.sh some-other.service
#
# Needs no root and changes nothing. Exit 0 if the running control plane would
# be accepted, 1 if it would be refused, 2 if the question could not be
# answered (which is not the same as a refusal and must not be read as one).
set -euo pipefail

# `${1-...}`, not `${1:-...}`: the second substitutes the default for an
# explicitly empty argument too, which would silently answer a different
# question than the one asked. An empty unit is a real mistake with a real
# consequence — it matches the leading empty segment of every cgroup path and
# so accepts every peer — so it has to reach the guard below.
UNIT="${1-tunel-cp.service}"

if [ -z "$UNIT" ]; then
    echo "!! an empty unit name matches every peer and is refused at config load" >&2
    exit 2
fi

echo "-- unit to require: $UNIT"

# The control plane is a *user* unit, in the operator's own manager. Ask
# systemd for its MainPID rather than pgrep: a pattern match would also find
# this script, an editor holding the file open, or a stale process.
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

# Whole-segment match, mirroring cgroup_names_unit: take the text after the
# last colon on each line, split on '/', compare each segment for equality.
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

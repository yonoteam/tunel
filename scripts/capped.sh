#!/usr/bin/env bash
# capped.sh — run a command under its own memory ceiling, below the resident's.
#
# Usage: scripts/capped.sh [-m 10G] [-u UNIT] [-n NAME] -- <command> [args...]
#
# Why: a resident's unit has a memory wall (MemoryMax, swap denied) that covers
# the coding session itself and every process it starts. On 10 November a
# single vitest walkthrough worker ran away to 23.4 GB anon inside a gate run;
# the kernel's OOM killer then took the whole resident, session included
# (kernel log: "Memory cgroup out of memory: Killed process ... node-MainThread
# ... anon-rss:24378264kB"). A test that runs away must fail the test, not the
# session ("a missing ceiling must make the test fail, not the machine").
#
# How: a transient user scope with MemoryMax and no swap. The scope is
# PartOf= the resident's own unit, so stopping the resident (the phone's Stop)
# stops the scope too. Outside a resident the PartOf is omitted. -u UNIT names
# the scope UNIT.scope; without it systemd-run picks a name. -n NAME is what
# this script's own messages call the command, for a caller that runs it
# through a wrapper.
#
# Exit status: the command's; 137 when the scope's ceiling killed it, with a
# line on stderr saying so.
set -uo pipefail

limit=10G
scope_unit=
name=
while [[ $# -gt 0 ]]; do
  case "$1" in
    -m) limit="$2"; shift 2 ;;
    -u) scope_unit="$2"; shift 2 ;;
    -n) name="$2"; shift 2 ;;
    --) shift; break ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) break ;;
  esac
done
[[ $# -gt 0 ]] || { echo "usage: capped.sh [-m 10G] [-u UNIT] [-n NAME] -- <command> [args...]" >&2; exit 2; }

props=(-p "MemoryMax=$limit" -p MemorySwapMax=0)
if [[ -n $scope_unit ]]; then
  props+=(--unit "$scope_unit")
fi
unit="$(basename "$(cut -d: -f3 /proc/self/cgroup)")"
if [[ "$unit" == resident-*.service ]]; then
  props+=(-p "PartOf=$unit")
fi

# The command runs as given. systemd 259 expands `${NAME}` in a scope's
# command line too, which emptied `${#workers[@]}` in run.sh's load driver.
systemd-run --user --scope --quiet --collect --expand-environment=no "${props[@]}" -- "$@"
status=$?
if [[ $status -eq 137 ]]; then
  echo "capped.sh: killed at the $limit ceiling (or by SIGKILL): ${name:-$*}" >&2
fi
exit $status

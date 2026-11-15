#!/usr/bin/env bash
# A resident that keeps spawning children, so killing the top process alone
# would leave the machine loaded. Only a cgroup-wide kill contains it.
set -euo pipefail

# Match the no-`--verbose` offline Claude probe used by the shim. The probe
# must end here; starting this fixture's process tree would hold launch open
# and run the stress workload before a resident session exists.
if [[ " $* " == *" --permission-prompt-tool "* && " $* " != *" --verbose "* ]]; then
    printf '%s\n' 'Error: When using --print, --output-format=stream-json requires --verbose' >&2
    exit 1
fi

printf '%s\n' '{"type":"system","subtype":"init","session_id":"forkbomb-1"}'
while true; do
    ( sleep 300 ) &
    sleep 0.2
done

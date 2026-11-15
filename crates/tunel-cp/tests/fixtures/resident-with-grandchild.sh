#!/usr/bin/env bash
# Stand-in for the resident shim in the stop test: spawns a child of its own
# that ignores SIGTERM and outlives nothing but a signal to the whole process
# group. The grandchild's pid is written into --dir so the test can watch it.
set -euo pipefail

dir=""
while [ $# -gt 0 ]; do
    case "$1" in
        --dir)
            dir="${2:-}"
            shift 2
            ;;
        *) shift ;;
    esac
done
[ -n "$dir" ] || {
    echo "fixture needs --dir" >&2
    exit 2
}
export TUNEL_TEST_DIR="$dir"

# The grandchild's stdio is detached so that a stop which fails to reach it
# leaves a clean assertion failure rather than a survivor holding the test
# runner's output pipe open.
bash -c '
    trap "" TERM INT HUP
    printf "%s\n" "$$" > "$TUNEL_TEST_DIR/grandchild.pid.tmp"
    mv "$TUNEL_TEST_DIR/grandchild.pid.tmp" "$TUNEL_TEST_DIR/grandchild.pid"
    while :; do sleep 1; done
' </dev/null > /dev/null 2>&1 &

while :; do sleep 1; done

#!/usr/bin/env bash
# Stand-in for a resident that ends on its own: records its pid so the test can
# wait for the exit, then exits successfully.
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

printf '%s\n' "$$" > "$dir/shim.pid.tmp"
mv "$dir/shim.pid.tmp" "$dir/shim.pid"

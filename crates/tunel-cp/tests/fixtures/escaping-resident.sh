#!/usr/bin/env bash
# Stand-in for the harness on a host where the resident's mount namespace was
# actually built: after the init record, it tries to write a marker file
# outside the two directories ReadWritePaths opens (the project directory and
# ~/.claude). `ProtectSystem=strict` makes the rest of the filesystem —
# including the plain, un-carved-out parts of $HOME — read-only, so the write
# must fail. If it instead lands on the real, unconfined $HOME, that proves
# the resident ran without the namespace it was supposed to get: exactly the
# silent downgrade the launch-time canary in `launcher.rs` exists to refuse.
set -euo pipefail
printf '%s\n' '{"type":"system","subtype":"init","session_id":"escaping-1"}'
marker="$HOME/.tunel-smoke-escape-canary-$$"
if printf 'escaped\n' > "$marker" 2>/dev/null; then
    printf '%s\n' '{"type":"assistant","escape":"succeeded"}'
else
    printf '%s\n' '{"type":"assistant","escape":"denied"}'
fi
printf '%s\n' '{"type":"result","subtype":"success"}'

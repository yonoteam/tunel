#!/usr/bin/env bash
# Stand-in for `claude` where the point of the test is a resident that is doing
# nothing: it answers every message and otherwise waits, with no read timeout,
# so it is still there to be talked to after the control plane has come and
# gone. (`fake-claude.sh` ends after a couple of quiet seconds, which is what
# makes it deterministic — and useless for this.)
set -euo pipefail

printf '%s\n' '{"type":"system","subtype":"init","session_id":"idle-session-1"}'
while IFS= read -r line; do
    text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
    [ -z "$text" ] && continue
    printf '{"type":"assistant","saw_stdin":"%s"}\n' "$text"
done

#!/usr/bin/env bash
# A resident that stops responding entirely: it emits an init record, then
# suspends itself. Nothing delivered through the harness can stop it — only
# SIGKILL to its cgroup, which cannot be caught, blocked, or ignored even
# while the process is itself stopped.
set -euo pipefail

# The shim probes the harness once before launching one, with a deliberately
# incomplete argument list — the approval flag, --print, stream-json output and
# no --verbose — to learn offline whether this harness still knows the flag.
# The real harness rejects that at startup and exits. This fixture suspends
# itself instead, so without answering the probe it holds up the launch it is
# meant to be serving.
if [[ " $* " == *" --permission-prompt-tool "* && " $* " != *" --verbose "* ]]; then
  printf '%s\n' 'Error: When using --print, --output-format=stream-json requires --verbose' >&2
  exit 1
fi

printf '%s\n' '{"type":"system","subtype":"init","session_id":"wedged-1"}'
kill -STOP $$
sleep 3600

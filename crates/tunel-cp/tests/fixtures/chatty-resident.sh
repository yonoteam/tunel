#!/usr/bin/env bash
# A harness that keeps producing records at a steady pace, whether or not
# anything is listening. Its pid goes into the working directory (the shim runs
# it with --dir as its cwd) so a test can prove the harness outlived a control
# plane that went away underneath it.
#
# CHATTY_COUNT records are emitted, numbered so a test can assert that every
# one of them arrived exactly once and in order across the outage.
set -euo pipefail

count="${CHATTY_COUNT:-12}"
delay="${CHATTY_DELAY:-0.2}"

printf '%s\n' "$$" > harness.pid.tmp
mv harness.pid.tmp harness.pid

printf '%s\n' '{"type":"system","subtype":"init","session_id":"chatty-1"}'
i=1
while [ "$i" -le "$count" ]; do
    printf '{"type":"assistant","n":%s}\n' "$i"
    sleep "$delay"
    i=$((i + 1))
done
printf '%s\n' '{"type":"result","subtype":"success"}'
printf 'done\n' > harness.done.tmp
mv harness.done.tmp harness.done

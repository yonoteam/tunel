#!/usr/bin/env bash
# A harness that does its work and exits at once, the way a short task does.
# Everything it emits is written before it goes, so nothing here justifies
# losing its trace.
set -euo pipefail
printf '%s\n' '{"type":"system","subtype":"init","session_id":"quick-1"}'
printf '%s\n' '{"type":"assistant","text":"done already"}'
printf '%s\n' '{"type":"result","subtype":"success"}'

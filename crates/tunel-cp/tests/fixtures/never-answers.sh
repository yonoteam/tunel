#!/usr/bin/env bash
# A harness that ignores whatever it is handed and simply runs. Stands in for
# one that does not reject the shim's probe arguments, which is the case the
# probe's deadline exists for: without it, the launch waits here forever.
set -euo pipefail
# A minute, not an hour: far longer than any probe deadline worth having, and
# short enough that a test which fails to kill this does not leave it behind
# for the rest of the day.
# Replace the shell so the probe owns the process that stays silent.
# A separate sleep would survive killing and reaping only the shell.
exec sleep 60

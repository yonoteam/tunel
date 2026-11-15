#!/usr/bin/env bash
# Stand-in for `claude` where the point of the test is a resident that takes
# more memory than its unit is allowed to have.
#
# It reports a session id first, so the record reaches `running` the way a real
# session does, waits long enough for the case around it to read the unit's
# ceilings off systemd, and then allocates until something stops it.
#
# ## It bounds itself, and that is the most important line in this file
#
# An earlier version did not, and the consequence was not theoretical: run
# against a launcher that had not yet applied `MemoryMax`, it grew to 6.2 GB
# beside a 21 GB coding session, drove the whole login slice to 85% memory
# pressure, and `systemd-oomd` killed both — the test subject and the session
# running the test. Recorded by `systemd-oomd` as "Considered 60 cgroups for
# killing", with those two at the top.
#
# The fault was structural, not a matter of care: the only thing bounding this
# fixture was the feature it exists to test. Any reason for that feature not to
# be in effect — a binary built before the change, a config key not yet read, a
# property systemd declines — turns a bounded experiment into an unbounded one,
# and the failure lands on whatever else is running on the machine rather than
# on the test.
#
# So the ceiling is enforced here as well, by this process, on itself.
# `ulimit -v` is a per-process address-space cap the kernel applies regardless
# of cgroups, systemd, or what the launcher did or did not do. If the unit's
# `MemoryMax` is absent, this fixture dies of its own accord at a quarter of a
# gigabyte and the case around it fails — which is the correct outcome, and is
# reached without touching anything else on the host.
#
# The number is deliberately well above any ceiling a test would set (the smoke
# case uses 64 MiB) and far below anything that matters to a machine, so it
# never masks the behaviour under test and never becomes the behaviour under
# test.
#
# ## Two measured details
#
# The bytes come from `os.urandom` rather than being a repeated character, and
# that is not a detail: a buffer of one repeated byte is absorbed by the
# kernel's compressed swap and a 64 MiB ceiling is never reached at all —
# measured on this machine, where a 400 MiB allocation of `b"x"` under
# `MemoryMax=64M` completed successfully and the unit exited `Result=success`.
#
# The pace is deliberate too. It grows in 8 MiB steps with a pause between
# them, so a case that has not yet denied this unit swap cannot drive the host
# into one before it does.
set -euo pipefail

# Match the no-`--verbose` offline Claude probe used by the shim. If the probe
# enters the bounded allocator below, the unit can OOM before any session is
# launched or reported.
if [[ " $* " == *" --permission-prompt-tool "* && " $* " != *" --verbose "* ]]; then
    printf '%s\n' 'Error: When using --print, --output-format=stream-json requires --verbose' >&2
    exit 1
fi

# 256 MiB of address space, this process and its children. Set before anything
# is allocated, and never raised — `ulimit` is one-way downward for an
# unprivileged process, so nothing this fixture runs later can undo it.
ulimit -v $((256 * 1024))

printf '%s\n' '{"type":"system","subtype":"init","session_id":"greedy-session-1"}'
sleep 3
python3 -c '
import os, time
held = bytearray()
while True:
    held.extend(os.urandom(8 << 20))
    time.sleep(0.1)
'

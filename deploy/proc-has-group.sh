#!/usr/bin/env bash
# Usage: proc-has-group.sh <pid> <gid>
# Exit 0 if the running process has the supplementary group, 1 otherwise.
#
# Supplementary groups are fixed at process start. Adding an account to a
# group does not update its running systemd user manager or the services that
# manager subsequently launches. The control plane can therefore report
# active while retrying a tunnel socket it has no permission to open.
# Read the kernel's process group list rather than relying on unit activity.
# Treat unreadable process state as a failed check, because it cannot prove
# that the required group is present.
set -uo pipefail

pid=${1:-}
gid=${2:-}
if [ -z "$pid" ] || [ -z "$gid" ]; then
    echo "usage: proc-has-group.sh <pid> <gid>" >&2
    exit 2
fi

status=/proc/$pid/status
[ -r "$status" ] || exit 1

# Match complete group IDs so 100 cannot match 1000.
# The kernel uses a tab after `Groups:`, so the first ID may have no leading
# space. Convert tabs to spaces and pad the list to match the first and last
# IDs by the same rule as the other entries.
groups_line=$(grep '^Groups:' "$status" 2>/dev/null) || exit 1
groups_line=${groups_line#Groups:}
groups_line=${groups_line//$'\t'/ }
case " $groups_line " in
    *" $gid "*) exit 0 ;;
    *) exit 1 ;;
esac

#!/usr/bin/env bash
# Does a running process carry a given supplementary group?
#
#   proc-has-group.sh <pid> <gid>     exit 0 if it does, 1 if it does not
#
# Supplementary groups are fixed when a process starts. Adding an account to a
# group does nothing for anything already running under it -- including its
# systemd user manager, which is the parent of every user service it later
# launches. A control plane started by such a manager comes up perfectly and
# then cannot open the tunnel socket, retrying forever while the unit reports
# itself active the whole time.
#
# So "is the unit active" cannot answer this. The kernel's own record of the
# process's groups can, and that is what this reads.
#
# A process that cannot be read is reported as NOT holding the group: an
# unreadable process is unknown, and unknown must not pass a check whose whole
# job is to catch a missing grant.
set -uo pipefail

pid=${1:-}
gid=${2:-}
if [ -z "$pid" ] || [ -z "$gid" ]; then
    echo "usage: proc-has-group.sh <pid> <gid>" >&2
    exit 2
fi

status=/proc/$pid/status
[ -r "$status" ] || exit 1

# Matched whole-word, because gid 100 is not gid 1000 and a substring match
# would report a boundary intact when it is not.
#
# The kernel separates the label from the list with a TAB, so the first gid
# carries no leading space and a naive " $gid " match silently misses it --
# which is the entry a check like this is most likely to be looking for. Tabs
# are folded to spaces first, and the list is padded on both sides so the first
# and last entries match on the same rule as the rest.
groups_line=$(grep '^Groups:' "$status" 2>/dev/null) || exit 1
groups_line=${groups_line#Groups:}
groups_line=${groups_line//$'\t'/ }
case " $groups_line " in
    *" $gid "*) exit 0 ;;
    *) exit 1 ;;
esac

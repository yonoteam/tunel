#!/usr/bin/env bash
# run.sh — the one way to run a build or a test on this machine.
#
# Usage:
#   scripts/run.sh [--no-wait] [--label TEXT] [-m LIMIT] -- <command> [args...]
#   scripts/run.sh [options] --everything        scripts/check.sh --everything
#   scripts/run.sh [options] --affected [BASE]   scripts/check.sh --affected [BASE]
#   scripts/run.sh [options] --load N [--cpu C] [--io W] -- <command> [args...]
#   scripts/run.sh --logs [N]                    the newest N run logs (default 10)
#   scripts/run.sh                               the gate's usage (takes no lock)
#
# What it guarantees:
#   - One run at a time per repository: a lock under the git common directory,
#     so every worktree of one clone shares it and separate clones do not.
#     A waiting run says who holds the lock and since when, once a minute
#     (TUNEL_RUN_WAIT_ANNOUNCE seconds when set). --no-wait exits 75 instead.
#   - One memory ceiling (-m, default 10G): the command runs in its own scope,
#     tunel-run-<pid>.scope, through scripts/capped.sh.
#   - Nothing outlives the run: when the command ends, every process still in
#     the scope is named ("left behind: <pid> <comm>") and the scope stopped,
#     before the lock is released. INT or TERM stops the scope at once.
#   - A nested call for the same repository (TUNEL_RUN_HOLDER, exported to
#     the command) runs its command directly, inside the outer run; a nested
#     --load is refused (exit 2). A holder for another repository is ignored.
#   - Writable caches: CARGO_HOME and npm_config_cache move under the state
#     directory when the usual ones are read-only, as they are in a resident
#     (or missing, in a directory that is).
#   - A log of every run that starts: <state dir>/logs/<UTC start>-<commit>-
#     <mode>-<runner pid>/ holds output.log (the command's stdout and stderr,
#     shown on the terminal as it is written) and run.txt (what ran, on which
#     commit, how long it waited and ran, its exit, its memory peak, what it
#     left behind, and the gates TUNEL_RUN_MANIFEST recorded). The last line
#     on stderr is `log: <directory>`.
#   - --load N runs the command N times in sequence beside a standard load
#     started inside the same scope and stopped with it: C busy loops
#     (default 8, named tunel-run-load-cpu) and W writers (default 2, named
#     tunel-run-load-io) that each write and fsync a 64 MiB file under the
#     checkout's tmp/run-load/ in a loop. One line per run (`run 3/20: PASS
#     4s`), then `load tally: 18 passed, 2 failed of 20`; exit 0 only when
#     every run passed, 1 otherwise. run.txt records load_passed, load_failed;
#     its memory peak includes the writers' page cache.
#   - A gate run (--everything, --affected) checks first what its selected
#     gates need (scripts/preflight.sh, before the lock, so a missing tool
#     fails in seconds), and once it holds the lock, that no test stack an
#     interrupted run left is still running (exit 3 when either fails).
#
# Without a systemd user manager there is no scope and so no ceiling; the run
# is refused (exit 3) unless TUNEL_RUN_ALLOW_UNCAPPED=1.
#
# Exit status: the command's (for --load, 0 or 1); 75 when --no-wait meets a
# held lock; 3 for a refused host or a failed preflight; the gate's own when
# its selection fails; 2 for a usage error; 128+N when signal N interrupted it.
set -uo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

usage() {
    sed -n '4,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

# No arguments: the gate prints its usage. No lock, no state written.
if [[ $# -eq 0 ]]; then
    exec "$script_dir/check.sh"
fi

no_wait=0
label=''
logs=''
limit=10G
mode=''
load=''
load_cpu=''
load_io=''
cmd=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --no-wait) no_wait=1; shift ;;
        --label) [[ $# -ge 2 ]] || usage; label=$2; shift 2 ;;
        -m) [[ $# -ge 2 ]] || usage; limit=$2; shift 2 ;;
        # Decimal, no leading zero: bash reads 08 as a bad octal number.
        --load) [[ $# -ge 2 && $2 =~ ^[1-9][0-9]*$ ]] || usage; load=$2; shift 2 ;;
        --cpu) [[ $# -ge 2 && $2 =~ ^(0|[1-9][0-9]*)$ ]] || usage; load_cpu=$2; shift 2 ;;
        --io) [[ $# -ge 2 && $2 =~ ^(0|[1-9][0-9]*)$ ]] || usage; load_io=$2; shift 2 ;;
        --everything | --affected)
            mode=${1#--}
            cmd=("$script_dir/check.sh" "$@")
            break ;;
        --) shift; mode=command; cmd=("$@"); break ;;
        --logs)
            logs=10
            if [[ $# -ge 2 && $2 =~ ^[0-9]+$ ]]; then logs=$2; shift; fi
            shift
            [[ $# -eq 0 ]] || usage
            break ;;
        -h | --help) sed -n '2,52p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) printf 'run.sh: unknown argument %q\n' "$1" >&2; usage ;;
    esac
done
[[ ${#cmd[@]} -gt 0 || -n $logs ]] || usage
# --cpu and --io shape a load; --load needs a command of its own.
if [[ -n $load ]]; then
    [[ $mode == command ]] || usage
    mode=load
elif [[ -n $load_cpu || -n $load_io ]]; then
    usage
fi

common_dir=$(git -C "$script_dir" rev-parse --path-format=absolute --git-common-dir) || exit 2
RUN_DIR="$common_dir/tunel-run"

# --logs: the newest directories first, by their UTC start in the name.
if [[ -n $logs ]]; then
    find "$RUN_DIR/logs" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -r | head -n "$logs" |
        while read -r dir; do
            exit_value=$(sed -n 's/^exit: //p' "$dir/run.txt" 2>/dev/null)
            duration=$(sed -n 's/^duration_s: //p' "$dir/run.txt" 2>/dev/null)
            printf '%s  exit: %s  duration_s: %s\n' "$dir" "${exit_value:-?}" "${duration:-?}"
        done
    exit 0
fi
[[ -n $label ]] || label=$(basename "$(git -C "$script_dir" rev-parse --show-toplevel)")

# Re-entry. A holder whose runner is gone is a stale variable, not a run, and
# a holder for another repository is not this repository's run: either way
# this run takes its own lock and scope.
if [[ -n ${TUNEL_RUN_HOLDER:-} ]] && kill -0 "${TUNEL_RUN_HOLDER##*:}" 2>/dev/null &&
    [[ ${TUNEL_RUN_HOLDER%:*} == "$common_dir" ]]; then
    # The command runs directly, so no load would be started beside it.
    if [[ $mode == load ]]; then
        printf 'run.sh: --load inside a run of this repository would run without its load; run it on its own\n' >&2
        exit 2
    fi
    exec "${cmd[@]}"
fi

# How the command will be contained: a scope (capped) or a session of its own
# (uncapped).
if systemctl --user show-environment >/dev/null 2>&1; then
    containment=scope
elif [[ ${TUNEL_RUN_ALLOW_UNCAPPED:-} == 1 ]]; then
    containment=uncapped
    printf 'run.sh: running uncapped\n' >&2
else
    printf 'run.sh: no systemd user manager, so no memory cap; set TUNEL_RUN_ALLOW_UNCAPPED=1 to run without one\n' >&2
    exit 3
fi

mkdir -p "$RUN_DIR" || exit 2

# Writable caches. Each substitution is announced once, on stderr. A cache
# that is missing is replaced only when it could not be made where it is.
unwritable() {
    if [[ -e $1 ]]; then
        [[ ! -w $1 ]]
    else
        [[ ! -w $(dirname "$1") ]]
    fi
}
# cargo and npm fall back to the account's home directory when HOME is unset.
home=${HOME:-$(getent passwd "$(id -u)" | cut -d: -f6)}
cargo_home=${CARGO_HOME:-$home/.cargo}
if unwritable "$cargo_home"; then
    substitute="$RUN_DIR/cargo-home"
    if [[ ! -d $substitute ]]; then
        # Copied aside and renamed into place, so a concurrent or interrupted
        # first use never leaves a half-copied home behind the final name.
        partial="$RUN_DIR/cargo-home.partial.$$"
        mkdir -p "$partial"
        for part in registry git config.toml; do
            if [[ -e $cargo_home/$part ]]; then
                cp -a "$cargo_home/$part" "$partial/"
            fi
        done
        mv -T "$partial" "$substitute" 2>/dev/null || rm -rf "$partial"
    fi
    export CARGO_HOME="$substitute"
    printf 'run.sh: %s is not writable; CARGO_HOME=%s\n' "$cargo_home" "$CARGO_HOME" >&2
fi
npm_cache=${npm_config_cache:-$home/.npm}
if unwritable "$npm_cache"; then
    export npm_config_cache="$RUN_DIR/npm-cache"
    mkdir -p "$npm_config_cache"
    printf 'run.sh: %s is not writable; npm_config_cache=%s\n' "$npm_cache" "$npm_config_cache" >&2
fi
# Twelve jobs at most, and never more than the host has processors.
if [[ -z ${CARGO_BUILD_JOBS:-} ]]; then
    jobs=12
    cpus=$(nproc 2>/dev/null)
    if [[ $cpus =~ ^[1-9][0-9]*$ ]] && ((cpus < jobs)); then
        jobs=$cpus
    fi
    export CARGO_BUILD_JOBS=$jobs
fi

# A gate run's selection and prerequisites, before waiting for the lock: a
# run that cannot pass should not queue for it. A selection that fails (an
# --affected run with nothing changed) exits with the gate's own message and
# status. Its stderr is shown only then: on success it repeats what the gate
# itself prints.
gate_run=no
if [[ $mode == everything || $mode == affected ]]; then
    gate_run=yes
    selection_err="$RUN_DIR/selection-$$.err"
    selection=$("$script_dir/check.sh" --list-selected "${cmd[@]:1}" 2>"$selection_err")
    selection_status=$?
    [[ $selection_status -eq 0 ]] || cat "$selection_err" >&2
    rm -f "$selection_err"
    [[ $selection_status -eq 0 ]] || exit "$selection_status"
    # One gate name per line.
    # shellcheck disable=SC2086
    "$script_dir/preflight.sh" $selection || exit $?
fi

# Signals. What an INT or TERM does depends on how far the run has got.
phase=start
interrupted=no
signal_status=0
flock_pid=''
cmd_pid=''
unit="tunel-run-$$"

on_signal() {
    local code=$1
    case $phase in
        start)
            exit "$code" ;;
        waiting)
            # The flock child shares our lock description: reap it, so it can
            # never take the lock after we have gone.
            if [[ -n $flock_pid ]]; then
                kill "$flock_pid" 2>/dev/null
                wait "$flock_pid" 2>/dev/null
            fi
            printf 'run.sh: interrupted while waiting for the test lock; nothing ran\n' >&2
            exit "$code" ;;
        locked)
            # Exiting closes descriptor 9, which releases the lock.
            printf 'run.sh: interrupted before the command started; nothing ran\n' >&2
            exit "$code" ;;
        running)
            interrupted=yes
            signal_status=$code
            case $containment in
                scope) systemctl --user kill --signal=TERM "$unit.scope" 9>&- 2>/dev/null ;;
                uncapped) kill -TERM -- "-$cmd_pid" 2>/dev/null ;;
            esac ;;
        *)
            interrupted=yes
            [[ $signal_status -ne 0 ]] || signal_status=$code ;;
    esac
}
trap 'on_signal 129' HUP
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

# The lock. Descriptor 9 is the runner's alone; every other child is started
# with it closed, so no leftover can hold the lock after the run.
describe_holder() {
    local holder=()
    [[ -r $RUN_DIR/holder ]] && mapfile -t holder <"$RUN_DIR/holder"
    printf '%s (%s) since %s' "${holder[0]:-?}" "${holder[1]:-?}" "${holder[2]:-?}"
}

exec 9>>"$RUN_DIR/lock"
wait_start=$EPOCHSECONDS
if [[ $no_wait -eq 1 ]]; then
    if ! flock -n 9; then
        printf 'run.sh: the test lock is held by %s; not waiting\n' "$(describe_holder)" >&2
        exit 75
    fi
else
    announce=${TUNEL_RUN_WAIT_ANNOUNCE:-60}
    phase=waiting
    while :; do
        # In the background and waited on, so a trapped signal is handled at
        # once rather than after flock returns.
        flock -w "$announce" 9 &
        flock_pid=$!
        wait "$flock_pid"
        status=$?
        flock_pid=''
        [[ $status -eq 0 ]] && break
        if [[ $status -ne 1 ]]; then
            printf 'run.sh: flock failed (%d) on %s\n' "$status" "$RUN_DIR/lock" >&2
            exit 2
        fi
        printf 'waiting for the test lock: held by %s; waited %d min\n' \
            "$(describe_holder)" $(((EPOCHSECONDS - wait_start) / 60)) >&2
    done
fi
# The lock is held from here on: a signal now is not one during the wait.
phase=locked

# Holding the lock, no stack of this repository can legitimately be running:
# one that is was left by an interrupted run, and would collide with this one.
if [[ $gate_run == yes ]]; then
    "$script_dir/preflight.sh" --leftovers 9>&- || exit $?
fi

start=$EPOCHSECONDS
lock_wait=$((start - wait_start))
# One line, whatever the command holds: the holder is read line by line.
command_line=$(printf '%q ' "${cmd[@]}")
command_line=${command_line% }
printf '%s\n%s\n%s\n' "$label" "$command_line" "$(date -Iseconds 9>&-)" >"$RUN_DIR/holder"
export TUNEL_RUN_HOLDER="$common_dir:$$"

# The log. What the command saw at its start: commit, base, dirty tree.
top=$(git -C "$script_dir" rev-parse --show-toplevel 9>&-)
commit=$(git -C "$top" rev-parse --short HEAD 9>&- 2>/dev/null)
base=''
if [[ $mode == affected ]]; then
    base=${cmd[2]:-$(git -C "$top" merge-base main HEAD 9>&- 2>/dev/null)}
    # The commit, even through an annotated tag; what was typed, when it
    # names nothing.
    resolved=$(git -C "$top" rev-parse --short "$base^{commit}" 9>&- 2>/dev/null) && base=$resolved
fi
dirty=no
[[ -z $(git -C "$top" status --porcelain 9>&- 2>/dev/null) ]] || dirty=yes
log="$RUN_DIR/logs/$(date -u -d "@$start" +%Y%m%dT%H%M%SZ 9>&-)-${commit:-none}-$mode-$$"
mkdir -p "$log" || exit 2
: >"$log/output.log"
export TUNEL_RUN_MANIFEST="$log/manifest"

# --load: run in place of the command, inside its containment, so the load
# shares the command's scope and stops with it.
#   load_driver RUNS CPUS IOS DIR TALLY <command>...
# Each worker says it is up only after it has taken its name, so the first
# run never starts beside a load that is not there yet. The workers are
# stopped before the tally, so a run that ends normally leaves none behind.
# TALLY holds "<passed> <failed>", rewritten after every run, so an
# interrupted run still records how far it got.
load_driver() {
    local runs=$1 cpus=$2 ios=$3 dir=$4 tally=$5 i
    shift 5
    local ready="$dir/ready-$$" workers=() passed=0 failed=0 started status result
    # A writer stops on TERM by stopping its dd first, so no write outlives it.
    local writer='trap '\''kill $! 2>/dev/null; wait; exit 0'\'' TERM
echo >&3
exec 3>&-
while :; do
    dd if=/dev/zero of="$1" bs=1M count=64 conv=fsync status=none &
    wait $! || { printf "run.sh: an io load writer stopped: dd failed on %s\n" "$1" >&2; exit 1; }
done'
    mkdir -p "$dir" || exit 2
    mkfifo "$ready" || exit 2
    exec 3<>"$ready"
    rm -f "$ready"
    for ((i = 0; i < cpus; i++)); do
        exec -a tunel-run-load-cpu bash -c 'echo >&3; exec 3>&-; while :; do :; done' &
        workers+=("$!")
    done
    for ((i = 0; i < ios; i++)); do
        exec -a tunel-run-load-io bash -c "$writer" tunel-run-load-io "$dir/io-$i" &
        workers+=("$!")
    done
    # A worker that dies before it signals leaves this wait to an interrupt.
    for ((i = 0; i < cpus + ios; i++)); do
        read -r _ <&3
    done
    exec 3>&-
    printf '%d %d\n' 0 0 >"$tally"
    for ((i = 1; i <= runs; i++)); do
        started=$EPOCHSECONDS
        "$@"
        status=$?
        if ((status == 0)); then
            passed=$((passed + 1))
            result=PASS
        else
            failed=$((failed + 1))
            result=FAIL
        fi
        printf 'run %d/%d: %s %ds\n' "$i" "$runs" "$result" $((EPOCHSECONDS - started))
        printf '%d %d\n' "$passed" "$failed" >"$tally"
    done
    if [[ ${#workers[@]} -gt 0 ]]; then
        kill "${workers[@]}" 2>/dev/null
        wait "${workers[@]}" 2>/dev/null
    fi
    printf 'load tally: %d passed, %d failed of %d\n' "$passed" "$failed" "$runs"
    ((failed == 0))
}

# The command, in the background and waited on, so INT or TERM reaches the
# trap at once instead of after the command ends. Its output goes straight to
# the log, never through a pipe, so a leftover holding it open cannot stall
# the run. In a scope, a wrapper reads the scope's memory peak after the
# command exits, while it is still inside. It outlives a TERM to the scope
# (the ceiling's OOM policy stops the scope, an interrupt signals it) long
# enough to pass the command's own status on, so capped.sh can report a kill
# at the ceiling; the trap does not reach the command, which starts with TERM
# at its default.
# No command substitution after the trap is set: bash parses one when it runs
# it, and a trap that fires during that parse corrupts it.
peak_wrapper='trap : TERM; "${@:2}"; s=$?; IFS=: read -r _ _ cg </proc/self/cgroup; cp "/sys/fs/cgroup$cg/memory.peak" "$1" 2>/dev/null; exit $s'
run_cmd=("${cmd[@]}")
if [[ $mode == load ]]; then
    run_cmd=(bash -c "$(declare -f load_driver)"'; load_driver "$@"' tunel-run-load
        "$load" "${load_cpu:-8}" "${load_io:-2}" "$top/tmp/run-load" "$log/load" "${cmd[@]}")
fi
phase=running
case $containment in
    scope) "$script_dir/capped.sh" -m "$limit" -u "$unit" -n "$command_line" -- \
        bash -c "$peak_wrapper" tunel-run-wrapper "$log/memory.peak" "${run_cmd[@]}" \
        >"$log/output.log" 2>&1 9>&- & ;;
    uncapped) setsid "${run_cmd[@]}" >"$log/output.log" 2>&1 9>&- & ;;
esac
cmd_pid=$!
# The terminal's view of the log; it ends when the command does.
tail -n +1 -s 0.2 -f --pid="$cmd_pid" "$log/output.log" 9>&- &
tail_pid=$!
while :; do
    wait "$cmd_pid"
    status=$?
    [[ $interrupted == yes ]] && break
    kill -0 "$cmd_pid" 2>/dev/null || break
done
phase=cleanup

# The command has ended (or been told to): name what is left and stop it.
left=()
case $containment in
    scope)
        cgroup=$(systemctl --user show -p ControlGroup --value "$unit.scope" 9>&- 2>/dev/null)
        if [[ -n $cgroup && -r /sys/fs/cgroup$cgroup/cgroup.procs ]]; then
            mapfile -t left <"/sys/fs/cgroup$cgroup/cgroup.procs"
        fi
        for pid in "${left[@]}"; do
            printf 'left behind: %s %s\n' "$pid" "$(cat "/proc/$pid/comm" 9>&- 2>/dev/null)" >&2
        done
        systemctl --user stop "$unit.scope" 9>&- 2>/dev/null ;;
    uncapped)
        # Reported, not stopped: without a scope nothing bounds what to stop.
        mapfile -t left < <(pgrep -s "$cmd_pid" 9>&-)
        for pid in "${left[@]}"; do
            printf 'left behind: %s %s\n' "$pid" "$(cat "/proc/$pid/comm" 9>&- 2>/dev/null)" >&2
        done ;;
esac
if [[ $interrupted == yes ]]; then
    # Reap the command now that its scope is stopped.
    wait "$cmd_pid" 2>/dev/null
    status=$signal_status
    printf 'run.sh: interrupted\n' >&2
fi
# The terminal has shown all of the output before the run's last lines. A
# signal here interrupts the wait, not the tail, so wait until it is gone.
while :; do
    wait "$tail_pid" 2>/dev/null
    [[ $? -gt 128 ]] && kill -0 "$tail_pid" 2>/dev/null || break
done
duration=$((EPOCHSECONDS - start))

# run.txt, written whole and renamed into place.
selected=''
gate_lines=()
if [[ -r $log/manifest ]]; then
    while IFS= read -r line; do
        case $line in
            'selected:'*) selected=${line#selected:}; selected=${selected# } ;;
            '') ;;
            *) gate_lines+=("gate: $line") ;;
        esac
    done <"$log/manifest"
fi
peak=''
[[ -r $log/memory.peak ]] && read -r peak <"$log/memory.peak"
load_passed=''
load_failed=''
[[ -r $log/load ]] && read -r load_passed load_failed <"$log/load"
{
    printf 'command: %s\n' "$command_line"
    printf 'mode: %s\n' "$mode"
    printf 'label: %s\n' "$label"
    printf 'commit: %s\n' "$commit"
    printf 'base: %s\n' "$base"
    printf 'dirty: %s\n' "$dirty"
    printf 'started: %s\n' "$(date -u -d "@$start" +%Y-%m-%dT%H:%M:%SZ 9>&-)"
    printf 'lock_wait_s: %s\n' "$lock_wait"
    printf 'duration_s: %s\n' "$duration"
    printf 'exit: %s\n' "$status"
    printf 'interrupted: %s\n' "$interrupted"
    printf 'memory_peak_bytes: %s\n' "$peak"
    printf 'left_behind: %s\n' "${left[*]}"
    printf 'selected: %s\n' "$selected"
    printf 'load_passed: %s\n' "$load_passed"
    printf 'load_failed: %s\n' "$load_failed"
    [[ ${#gate_lines[@]} -eq 0 ]] || printf '%s\n' "${gate_lines[@]}"
} >"$log/run.txt.partial" && mv "$log/run.txt.partial" "$log/run.txt"

exec 9>&-
printf 'log: %s\n' "$log" >&2
exit "$status"

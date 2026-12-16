#!/usr/bin/env bash
#
# Run by scripts/test-check.sh to check capped.sh, run.sh and preflight.sh.
#
# Start independent runs in make_repo fixtures with TUNEL_RUN_HOLDER and
# TUNEL_RUN_MANIFEST unset. Each run then gets its fixture's lock and a small
# scope without writing into the enclosing gate's log. Nested-run tests set
# TUNEL_RUN_HOLDER explicitly. Skip scope assertions without a user manager.
#
# Scratch lives under tmp/t/run-test/, which scripts/run.sh empties at the
# start of a run and after a run that passed. Run directly, the script reuses
# what an earlier run left there.

set -uo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
scratch="$repo_root/tmp/t/run-test"
mkdir -p "$scratch"

failures=0
current=''

t_begin() {
    current=$1
    printf -- '--- %s\n' "$current"
}

t_fail() {
    failures=$((failures + 1))
    printf 'FAIL %s: %s\n' "$current" "$1" >&2
}

t_equal() {
    local label=$1 expected=$2 actual=$3
    if [[ $actual != "$expected" ]]; then
        t_fail "$(printf '%s mismatch\nexpected:\n%s\nactual:\n%s' "$label" "$expected" "$actual")"
        return 1
    fi
}

t_contains() {
    local label=$1 needle=$2 file=$3
    if ! grep -Fq -- "$needle" "$file" 2>/dev/null; then
        t_fail "$(printf '%s: %q missing from %s:\n%s' "$label" "$needle" "$file" "$(cat "$file" 2>/dev/null)")"
        return 1
    fi
}

t_skip() {
    printf 'SKIP %s: %s\n' "$1" "$2"
}

have_user_manager() {
    systemctl --user show-environment >/dev/null 2>&1
}

make_repo() {
    local repo=$1 script
    mkdir -p "$repo/scripts"
    for script in run.sh capped.sh preflight.sh install-asr.sh; do
        if [[ -f $repo_root/scripts/$script ]]; then
            cp "$repo_root/scripts/$script" "$repo/scripts/$script"
        fi
    done
    cat >"$repo/scripts/check.sh" <<'EOF'
#!/usr/bin/env bash
if [[ $# -eq 0 ]]; then
    printf 'make check-everything   every gate; before a merge to main and before a deploy\n' >&2
    printf 'make check-affected     only the gates the changed files can affect [BASE=<rev>]\n' >&2
    exit 2
fi
EOF
    chmod +x "$repo/scripts/"*.sh
    printf 'tmp/\n' >"$repo/.gitignore"
    # Reuse existing fixtures with a new commit containing current scripts.
    [[ -d $repo/.git ]] || git -C "$repo" init -q -b main
    git -C "$repo" add -A
    git -C "$repo" -c user.name=t -c user.email=t@t commit -q --allow-empty -m fixture
}

capped="$repo_root/scripts/capped.sh"

t_begin 'capped passes the status through'
if have_user_manager; then
    bash "$capped" -m 256M -- bash -c 'exit 7' >"$scratch/status.out" 2>&1
    t_equal 'exit status' 7 "$?" || cat "$scratch/status.out" >&2
else
    t_skip "$current" 'no user manager'
fi

t_begin 'capped names its scope'
if have_user_manager; then
    unit="tunel-run-test-$$"
    bash "$capped" -m 256M -u "$unit" -- bash -c 'cut -d: -f3 /proc/self/cgroup' >"$scratch/scope.out" 2>&1
    t_equal 'scope' "$unit.scope" "$(basename "$(tail -n 1 "$scratch/scope.out")")"
else
    t_skip "$current" 'no user manager'
fi

t_begin 'capped runs the command text as given'
if have_user_manager; then
    # systemd 259 expands ${NAME} in a scope's command line unless told not to.
    bash "$capped" -m 256M -- bash -c 'x=(a b); printf "%s %s\n" "${#x[@]}" "${HOME:+set}"' >"$scratch/expand.out" 2>&1
    t_equal 'output' '2 set' "$(tail -n 1 "$scratch/expand.out")" || cat "$scratch/expand.out" >&2
else
    t_skip "$current" 'no user manager'
fi

# Use writable homes so fixture runs neither copy read-only host caches nor
# print substitution notices before the output under test. Read-only-home
# scenarios override these paths.
export CARGO_HOME="$scratch/cargo-home" npm_config_cache="$scratch/npm-cache"
mkdir -p "$CARGO_HOME" "$npm_config_cache"

# Allow uncapped lock tests without a user manager. Scope tests skip there.
if ! have_user_manager; then
    export TUNEL_RUN_ALLOW_UNCAPPED=1
fi

# Use owned_env directly for background runs so $! names the runner rather
# than a function's subshell.
owned_env=(env -u TUNEL_RUN_HOLDER -u TUNEL_RUN_MANIFEST)
owned() {
    "${owned_env[@]}" bash "$@"
}

run_dir_of() {
    printf '%s/tunel-run' "$(git -C "$1" rev-parse --path-format=absolute --git-common-dir)"
}

fifo() {
    [[ -p $1 ]] || mkfifo "$1"
}

# Open the release FIFO before announcing startup so an early release is retained.
hold_cmd() {
    printf 'exec 3<>%q; echo started >%q; read -r _ <&3' "$2" "$1"
}

# Report `exited` if the runner ends before writing to the FIFO so early
# failures cannot hang the test.
await() {
    local fifo=$1 pid=$2 line ready="$scratch/watcher-ready-$BASHPID"
    fifo "$ready"
    {
        trap 'exit' TERM INT
        tail --pid="$pid" -f /dev/null &
        local tail_pid=$!
        trap 'kill "$tail_pid" 2>/dev/null || true; wait "$tail_pid" 2>/dev/null || true' EXIT
        printf 'ready\n' >"$ready"
        wait "$tail_pid"
        trap - EXIT
        printf 'exited\n' 1<>"$fifo"
    } >/dev/null 2>&1 &
    local watcher=$!
    # Wait for the tail PID and EXIT trap before cancellation can occur.
    read -r _ <"$ready"
    read -r line <"$fifo"
    kill "$watcher" 2>/dev/null || true
    wait "$watcher" 2>/dev/null || true
    printf '%s' "$line"
}

# Skip earlier output such as `running uncapped` on hosts without a user
# manager. Report `exited` if the runner ends before writing the target line.
await_line() {
    local fifo=$1 pid=$2 needle=$3 line ready="$scratch/watcher-ready-$BASHPID"
    fifo "$ready"
    {
        trap 'exit' TERM INT
        tail --pid="$pid" -f /dev/null &
        local tail_pid=$!
        trap 'kill "$tail_pid" 2>/dev/null || true; wait "$tail_pid" 2>/dev/null || true' EXIT
        printf 'ready\n' >"$ready"
        wait "$tail_pid"
        trap - EXIT
        printf 'exited\n' 1<>"$fifo"
    } >/dev/null 2>&1 &
    local watcher=$!
    # Wait for the tail PID and EXIT trap before cancellation can occur.
    read -r _ <"$ready"
    while read -r line <"$fifo"; do
        [[ $line == *"$needle"* || $line == exited ]] && break
    done
    kill "$watcher" 2>/dev/null || true
    wait "$watcher" 2>/dev/null || true
    printf '%s' "$line"
}

# Open the FIFO read-write so releasing an exited holder cannot block.
release() {
    printf 'go\n' 1<>"$1"
}

start_holder() {
    local repo=$1 tag=$2
    fifo "$scratch/$tag.started"
    fifo "$scratch/$tag.release"
    "${owned_env[@]}" bash "$repo/scripts/run.sh" --label first -- bash -c "$(hold_cmd "$scratch/$tag.started" "$scratch/$tag.release")" \
        >"$scratch/$tag.a.out" 2>&1 &
    a=$!
    t_equal 'A started' started "$(await "$scratch/$tag.started" "$a")" || cat "$scratch/$tag.a.out" >&2
}

finish_holder() {
    local tag=$1
    release "$scratch/$tag.release"
    wait "$a"
    t_equal 'A exit' 0 "$?" || cat "$scratch/$tag.a.out" >&2
}

t_begin 'make_repo copies run.sh'
make_repo "$scratch/copied"
[[ -f $scratch/copied/scripts/run.sh ]] || t_fail 'scripts/run.sh missing from the fixture'

t_begin 'serialises two runs'
repo="$scratch/serial"
make_repo "$repo"
start_holder "$repo" serial
owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/serial.b.out" 2>&1
t_equal 'B while A holds' 75 "$?" || cat "$scratch/serial.b.out" >&2
finish_holder serial
owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/serial.b.out" 2>&1
t_equal 'B after A' 0 "$?" || cat "$scratch/serial.b.out" >&2

t_begin 'serialises across worktrees'
repo="$scratch/across"
make_repo "$repo"
wt="$scratch/across-wt"
[[ -d $wt ]] || git -C "$repo" worktree add -q --detach "$wt" main
git -C "$wt" checkout -q --detach main
start_holder "$repo" across
owned "$wt/scripts/run.sh" --no-wait -- true >"$scratch/across.b.out" 2>&1
t_equal 'B in the worktree while A holds' 75 "$?" || cat "$scratch/across.b.out" >&2
finish_holder across
owned "$wt/scripts/run.sh" --no-wait -- true >"$scratch/across.b.out" 2>&1
t_equal 'B in the worktree after A' 0 "$?" || cat "$scratch/across.b.out" >&2

t_begin 'independent clones do not share a lock'
repo="$scratch/clone-a"
make_repo "$repo"
make_repo "$scratch/clone-b"
start_holder "$repo" clone
owned "$scratch/clone-b/scripts/run.sh" --no-wait -- true >"$scratch/clone.b.out" 2>&1
t_equal 'B in another repository while A holds' 0 "$?" || cat "$scratch/clone.b.out" >&2
finish_holder clone

t_begin 'names the holder'
repo="$scratch/names"
make_repo "$repo"
start_holder "$repo" names
fifo "$scratch/names.b.err"
exec 4<>"$scratch/names.b.err"
TUNEL_RUN_WAIT_ANNOUNCE=1 "${owned_env[@]}" bash "$repo/scripts/run.sh" --label second -- true \
    >"$scratch/names.b.out" 2>"$scratch/names.b.err" &
b=$!
first=$(await_line "$scratch/names.b.err" "$b" 'waiting for the test lock')
[[ $first == *'held by first'* ]] || t_fail "B's waiting line does not name A: $first"
finish_holder names
wait "$b"
t_equal 'B exit' 0 "$?" || cat "$scratch/names.b.out" >&2
exec 4<&-

t_begin 'a waiting run can be cancelled'
repo="$scratch/cancel"
make_repo "$repo"
start_holder "$repo" cancel
fifo "$scratch/cancel.b.err"
exec 4<>"$scratch/cancel.b.err"
# Give B its own process group to detect children remaining after cancellation.
TUNEL_RUN_WAIT_ANNOUNCE=1 setsid "${owned_env[@]}" bash "$repo/scripts/run.sh" --label second -- true \
    >"$scratch/cancel.b.out" 2>"$scratch/cancel.b.err" &
b=$!
first=$(await_line "$scratch/cancel.b.err" "$b" 'waiting for the test lock')
[[ $first == *'waiting for the test lock'* ]] || t_fail "B is not waiting: $first"
kill -TERM "$b"
wait "$b"
status=$?
[[ $status -ne 0 ]] || t_fail 'a cancelled wait exited 0'
kill -0 "$a" 2>/dev/null || t_fail 'A no longer holds'
left=$(pgrep -g "$b")
t_equal "processes left in B's group" '' "$left"
exec 4<&-
finish_holder cancel
owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/cancel.c.out" 2>&1
t_equal 'a run after the cancel' 0 "$?" || cat "$scratch/cancel.c.out" >&2

t_begin 'children do not inherit the lock descriptor'
repo="$scratch/fd"
make_repo "$repo"
# Ignore readlink's failure on the directory descriptor closed after glob expansion.
owned "$repo/scripts/run.sh" -- bash -c 'readlink /proc/self/fd/*; exit 0' >"$scratch/fd.out" 2>/dev/null
t_equal 'exit' 0 "$?"
# The output.log descriptor proves the listing ran even when no lock fd leaked.
t_contains 'the listing ran' '/output.log' "$scratch/fd.out"
if grep -Fxq -- "$(run_dir_of "$repo")/lock" "$scratch/fd.out"; then
    t_fail "the command holds $(run_dir_of "$repo")/lock"
fi

t_begin 'a leftover does not keep the lock'
if have_user_manager; then
    repo="$scratch/leftover"
    make_repo "$repo"
    pidfile="$scratch/leftover.pid"
    owned "$repo/scripts/run.sh" -- bash -c "setsid sleep infinity & echo \$! >$(printf %q "$pidfile")" \
        >"$scratch/leftover.out" 2>&1
    t_equal 'exit' 0 "$?" || cat "$scratch/leftover.out" >&2
    leftover=$(cat "$pidfile")
    t_contains 'reported' "left behind: $leftover" "$scratch/leftover.out"
    if kill -0 "$leftover" 2>/dev/null; then
        t_fail "leftover $leftover still runs"
        kill "$leftover"
    fi
    owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/leftover.b.out" 2>&1
    t_equal 'a run after it' 0 "$?" || cat "$scratch/leftover.b.out" >&2
else
    t_skip "$current" 'no user manager'
fi

t_begin 'an interrupted run cleans up at once'
if have_user_manager; then
    repo="$scratch/interrupt"
    make_repo "$repo"
    start_holder "$repo" interrupt
    kill -TERM "$a"
    # Leave the release FIFO unwritten so only TERM handling can end the run.
    wait "$a"
    status=$?
    [[ $status -ne 0 ]] || t_fail 'an interrupted run exited 0'
    state=$(systemctl --user is-active "tunel-run-$a.scope" 2>/dev/null)
    [[ $state != active ]] || t_fail "scope tunel-run-$a.scope is $state"
    owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/interrupt.b.out" 2>&1
    t_equal 'a run after it' 0 "$?" || cat "$scratch/interrupt.b.out" >&2
    release "$scratch/interrupt.release"
else
    t_skip "$current" 'no user manager'
fi

t_begin 'a nested run for the same repository inherits'
if have_user_manager; then
    repo="$scratch/nested"
    make_repo "$repo"
    owned "$repo/scripts/run.sh" -- bash -c '
        cut -d: -f3 /proc/self/cgroup
        bash "$1" --no-wait -- bash -c "cut -d: -f3 /proc/self/cgroup"
        echo "inner exit $?"' _ "$repo/scripts/run.sh" >"$scratch/nested.out" 2>"$scratch/nested.err"
    outer=$(sed -n 1p "$scratch/nested.out")
    [[ $(basename "$outer") == tunel-run-*.scope ]] || t_fail "outer cgroup is $outer"
    t_equal 'inner cgroup' "$outer" "$(sed -n 2p "$scratch/nested.out")" || cat "$scratch/nested.err" >&2
    t_equal 'inner' 'inner exit 0' "$(sed -n 3p "$scratch/nested.out")"
else
    t_skip "$current" 'no user manager'
fi

t_begin 'a nested --load is refused'
repo="$scratch/nested-load"
make_repo "$repo"
owned "$repo/scripts/run.sh" -- bash -c '
    bash "$1" --load 2 --cpu 0 --io 0 -- bash -c "echo inner ran"
    echo "inner exit $?"' _ "$repo/scripts/run.sh" >"$scratch/nested-load.out" 2>"$scratch/nested-load.err"
t_equal 'outer exit' 0 "$?" || cat "$scratch/nested-load.err" >&2
t_equal 'inner' 'inner exit 2' "$(grep '^inner' "$scratch/nested-load.out")"
t_contains 'refusal' 'run.sh: --load inside a run of this repository would run without its load; run it on its own' \
    "$scratch/nested-load.out"

t_begin 'a holder for another repository is ignored'
x="$scratch/nested-x"
y="$scratch/nested-y"
make_repo "$x"
make_repo "$y"
# Nesting across repositories must use Y's own lock and scope instead of X's.
owned "$x/scripts/run.sh" -- bash -c '
    cut -d: -f3 /proc/self/cgroup
    bash "$1" --label inner-y -- bash -c "cut -d: -f3 /proc/self/cgroup; head -n 1 \"\$0\"" "$2"
    echo "inner exit $?"' _ "$y/scripts/run.sh" "$(run_dir_of "$y")/holder" \
    >"$scratch/nested-xy.out" 2>"$scratch/nested-xy.err"
t_equal 'outer exit' 0 "$?" || cat "$scratch/nested-xy.err" >&2
# Filter inner-run diagnostics relayed from stderr into the outer log.
grep -v '^log: \|^run.sh: ' "$scratch/nested-xy.out" >"$scratch/nested-xy.lines"
t_equal "Y's holder during the run" inner-y "$(sed -n 3p "$scratch/nested-xy.lines")"
t_equal 'inner' 'inner exit 0' "$(sed -n 4p "$scratch/nested-xy.lines")"
if have_user_manager; then
    outer=$(sed -n 1p "$scratch/nested-xy.lines")
    inner=$(sed -n 2p "$scratch/nested-xy.lines")
    [[ $(basename "$outer") == tunel-run-*.scope ]] || t_fail "outer cgroup is $outer"
    [[ $(basename "$inner") == tunel-run-*.scope && $inner != "$outer" ]] ||
        t_fail "inner cgroup is $inner, outer $outer"
fi

t_begin 'a host without a manager is refused'
repo="$scratch/nomanager"
make_repo "$repo"
XDG_RUNTIME_DIR=/nonexistent DBUS_SESSION_BUS_ADDRESS='' env -u TUNEL_RUN_ALLOW_UNCAPPED \
    -u TUNEL_RUN_HOLDER -u TUNEL_RUN_MANIFEST bash "$repo/scripts/run.sh" -- true >"$scratch/nomanager.out" 2>&1
t_equal 'exit' 3 "$?"
t_contains 'refusal' 'run.sh: no systemd user manager, so no memory cap; set TUNEL_RUN_ALLOW_UNCAPPED=1 to run without one' \
    "$scratch/nomanager.out"
XDG_RUNTIME_DIR=/nonexistent DBUS_SESSION_BUS_ADDRESS='' TUNEL_RUN_ALLOW_UNCAPPED=1 \
    owned "$repo/scripts/run.sh" -- true >"$scratch/nomanager.out" 2>&1
t_equal 'exit uncapped' 0 "$?" || cat "$scratch/nomanager.out" >&2
t_contains 'announced' 'running uncapped' "$scratch/nomanager.out"

t_begin 'a read-only cargo home is replaced'
# Use a fresh fixture because cache substitution occurs once per repository.
# A reused fixture would already contain the replacement cache.
repo=$(mktemp -d "$scratch/rocargo.XXXXXX")
make_repo "$repo"
mkdir -p "$scratch/ro-cargo"
chmod 0700 "$scratch/ro-cargo"
printf '[build]\njobs = 3\n' >"$scratch/ro-cargo/config.toml"
chmod 0500 "$scratch/ro-cargo"
CARGO_HOME="$scratch/ro-cargo" owned "$repo/scripts/run.sh" -- bash -c 'printf "%s\n" "$CARGO_HOME"' \
    >"$scratch/rocargo.out" 2>"$scratch/rocargo.err"
t_equal 'exit' 0 "$?" || cat "$scratch/rocargo.err" >&2
substitute="$(run_dir_of "$repo")/cargo-home"
t_equal 'CARGO_HOME' "$substitute" "$(cat "$scratch/rocargo.out")"
t_equal 'announcement' "run.sh: $scratch/ro-cargo is not writable; CARGO_HOME=$substitute" \
    "$(grep -F 'CARGO_HOME=' "$scratch/rocargo.err")"
t_equal 'config.toml copied' "$(cat "$scratch/ro-cargo/config.toml")" "$(cat "$substitute/config.toml" 2>&1)"

t_begin 'a read-only npm cache is replaced and a missing one is not'
repo="$scratch/ronpm"
make_repo "$repo"
mkdir -p "$scratch/ro-npm"
chmod 0500 "$scratch/ro-npm"
npm_config_cache="$scratch/ro-npm" owned "$repo/scripts/run.sh" -- bash -c 'printf "%s\n" "$npm_config_cache"' \
    >"$scratch/ronpm.out" 2>"$scratch/ronpm.err"
t_equal 'exit' 0 "$?" || cat "$scratch/ronpm.err" >&2
substitute="$(run_dir_of "$repo")/npm-cache"
t_equal 'npm_config_cache' "$substitute" "$(cat "$scratch/ronpm.out")"
t_equal 'announcement' "run.sh: $scratch/ro-npm is not writable; npm_config_cache=$substitute" \
    "$(grep -F 'npm_config_cache=' "$scratch/ronpm.err")"
[[ -d $substitute ]] || t_fail "$substitute was not made"
missing="$scratch/npm-missing/cache"
mkdir -p "$scratch/npm-missing"
npm_config_cache="$missing" owned "$repo/scripts/run.sh" -- bash -c 'printf "%s\n" "$npm_config_cache"' \
    >"$scratch/ronpm.out" 2>"$scratch/ronpm.err"
t_equal 'exit, missing' 0 "$?" || cat "$scratch/ronpm.err" >&2
t_equal 'npm_config_cache, missing' "$missing" "$(cat "$scratch/ronpm.out")"
if grep -Fq 'not writable' "$scratch/ronpm.err"; then
    t_fail "a missing cache in a writable directory was replaced: $(cat "$scratch/ronpm.err")"
fi

t_begin "no arguments prints the gate's usage"
repo="$scratch/noargs"
make_repo "$repo"
owned "$repo/scripts/run.sh" >"$scratch/noargs.out" 2>&1
t_equal 'exit' 2 "$?"
t_contains 'usage' 'make check-everything' "$scratch/noargs.out"
[[ ! -e $(run_dir_of "$repo")/holder ]] || t_fail 'no-argument run wrote a holder'

log_of() {
    sed -n 's/^log: //p' "$1" | tail -n 1
}

log_by_pid() {
    find "$(run_dir_of "$1")/logs" -mindepth 1 -maxdepth 1 -name "*-$2" 2>/dev/null | sort | tail -n 1
}

field() {
    sed -n "s/^$2: \{0,1\}//p" "$1/run.txt" 2>/dev/null | head -n 1
}

t_begin 'a run leaves a log'
repo="$scratch/log"
make_repo "$repo"
owned "$repo/scripts/run.sh" -- bash -c 'echo hello; exit 3' >"$scratch/log.out" 2>"$scratch/log.err"
t_equal 'exit' 3 "$?" || cat "$scratch/log.err" >&2
t_equal 'last stderr line' log "$(tail -n 1 "$scratch/log.err" | cut -d: -f1)"
dir=$(log_of "$scratch/log.err")
if [[ -z $dir || ! -d $dir ]]; then
    t_fail "no log directory named: $(cat "$scratch/log.err")"
else
    [[ $(basename "$dir") =~ ^[0-9]{8}T[0-9]{6}Z-$(git -C "$repo" rev-parse --short HEAD)-command-[0-9]+$ ]] ||
        t_fail "directory name $(basename "$dir")"
    t_contains 'output.log' hello "$dir/output.log"
    t_contains 'the terminal shows the output' hello "$scratch/log.out"
    t_equal 'keys' 'command mode label commit base dirty started lock_wait_s duration_s exit interrupted memory_peak_bytes left_behind selected load_passed load_failed' \
        "$(cut -d: -f1 "$dir/run.txt" | paste -sd' ')"
    t_equal 'exit:' 3 "$(field "$dir" exit)"
    t_equal 'mode:' command "$(field "$dir" mode)"
    t_equal 'interrupted:' no "$(field "$dir" interrupted)"
    t_equal 'dirty:' no "$(field "$dir" dirty)"
    t_equal 'base:' '' "$(field "$dir" base)"
    t_equal 'commit:' "$(git -C "$repo" rev-parse --short HEAD)" "$(field "$dir" commit)"
    if have_user_manager; then
        [[ $(field "$dir" memory_peak_bytes) =~ ^[0-9]+$ ]] ||
            t_fail "memory_peak_bytes is not a number: $(cat "$dir/run.txt")"
    else
        t_equal 'memory_peak_bytes uncapped' '' "$(field "$dir" memory_peak_bytes)"
    fi
fi

t_begin 'two runs in one second keep two logs'
repo="$scratch/log-two"
make_repo "$repo"
owned "$repo/scripts/run.sh" -- true 2>"$scratch/log-two.1.err"
owned "$repo/scripts/run.sh" -- true 2>"$scratch/log-two.2.err"
one=$(log_of "$scratch/log-two.1.err")
two=$(log_of "$scratch/log-two.2.err")
[[ -n $one && -d $one && -n $two && -d $two ]] || t_fail "logs: '$one' '$two'"
[[ $one != "$two" ]] || t_fail "both runs logged to $one"

t_begin 'lock wait is recorded'
repo="$scratch/log-wait"
make_repo "$repo"
start_holder "$repo" log-wait
fifo "$scratch/log-wait.b.err"
exec 4<>"$scratch/log-wait.b.err"
TUNEL_RUN_WAIT_ANNOUNCE=1 "${owned_env[@]}" bash "$repo/scripts/run.sh" -- true \
    >"$scratch/log-wait.b.out" 2>"$scratch/log-wait.b.err" &
b=$!
first=$(await_line "$scratch/log-wait.b.err" "$b" 'waiting for the test lock')
[[ $first == *'waiting for the test lock'* ]] || t_fail "B is not waiting: $first"
finish_holder log-wait
wait "$b"
t_equal 'B exit' 0 "$?"
exec 4<&-
a_dir=$(log_by_pid "$repo" "$a")
b_dir=$(log_by_pid "$repo" "$b")
wait_s=$(field "$b_dir" lock_wait_s)
# The announcement interval is one second, so B must record at least that wait.
[[ $wait_s =~ ^[0-9]+$ && $wait_s -ge 1 ]] || t_fail "B's lock_wait_s is '$wait_s' in '$b_dir'"
a_started=$(field "$a_dir" started)
b_started=$(field "$b_dir" started)
[[ -n $a_started && -n $b_started ]] || t_fail "started: A '$a_started', B '$b_started'"
[[ ! $b_started < $a_started ]] || t_fail "B started $b_started, before A's $a_started"

t_begin 'a leftover is recorded and does not stall the log'
if have_user_manager; then
    repo="$scratch/log-leftover"
    make_repo "$repo"
    pidfile="$scratch/log-leftover.pid"
    # The leftover inherits the command's stdout and keeps it open.
    owned "$repo/scripts/run.sh" -- bash -c "setsid sleep infinity & echo \$! >$(printf %q "$pidfile")" \
        >"$scratch/log-leftover.out" 2>"$scratch/log-leftover.err"
    t_equal 'exit' 0 "$?" || cat "$scratch/log-leftover.err" >&2
    leftover=$(cat "$pidfile")
    dir=$(log_of "$scratch/log-leftover.err")
    t_equal 'left_behind:' "$leftover" "$(field "$dir" left_behind)"
    if kill -0 "$leftover" 2>/dev/null; then
        t_fail "leftover $leftover still runs"
        kill "$leftover"
    fi
else
    t_skip "$current" 'no user manager'
fi

t_begin 'an interrupted gate run records what finished'
repo="$scratch/log-gate"
make_repo "$repo"
cat >"$repo/scripts/check.sh" <<'CHECK'
#!/usr/bin/env bash
[[ ${1:-} == --list-selected ]] && exit 0
[[ ${1:-} == --everything ]] || exit 2
exec 3<>"$TEST_RELEASE"
printf 'selected: a b c\nPASS a 1s\n' >"$TUNEL_RUN_MANIFEST"
echo started >"$TEST_STARTED"
read -r _ <&3
CHECK
fifo "$scratch/log-gate.started"
fifo "$scratch/log-gate.release"
TEST_STARTED="$scratch/log-gate.started" TEST_RELEASE="$scratch/log-gate.release" \
    "${owned_env[@]}" bash "$repo/scripts/run.sh" --everything >"$scratch/log-gate.out" 2>"$scratch/log-gate.err" &
g=$!
t_equal 'gate started' started "$(await "$scratch/log-gate.started" "$g")" || cat "$scratch/log-gate.err" >&2
kill -TERM "$g"
wait "$g"
t_equal 'exit' 143 "$?" || cat "$scratch/log-gate.err" >&2
dir=$(log_of "$scratch/log-gate.err")
t_equal 'mode:' everything "$(field "$dir" mode)"
t_equal 'interrupted:' yes "$(field "$dir" interrupted)"
t_equal 'exit:' 143 "$(field "$dir" exit)"
t_equal 'dirty:' yes "$(field "$dir" dirty)"
t_equal 'selected:' 'a b c' "$(field "$dir" selected)"
t_equal 'gate: lines' 'gate: PASS a 1s' "$(grep '^gate:' "$dir/run.txt" 2>&1)"
release "$scratch/log-gate.release"

t_begin '--logs lists newest first'
repo="$scratch/log-list"
make_repo "$repo"
for n in 1 2 3; do
    d="$(run_dir_of "$repo")/logs/2026010${n}T000000Z-abc1234-command-10$n"
    mkdir -p "$d"
    printf 'command: true\nmode: command\nexit: %s\nduration_s: %s\n' "$n" "$((n + 10))" >"$d/run.txt"
done
owned "$repo/scripts/run.sh" --logs >"$scratch/log-list.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$scratch/log-list.out" >&2
t_equal 'order' '103 102 101' "$(sed 's/ .*//; s/.*-//' "$scratch/log-list.out" | paste -sd' ')"
t_contains 'exit and duration' 'exit: 3  duration_s: 13' "$scratch/log-list.out"
owned "$repo/scripts/run.sh" --logs 2 >"$scratch/log-list.out" 2>&1
t_equal 'two newest' '103 102' "$(sed 's/ .*//; s/.*-//' "$scratch/log-list.out" | paste -sd' ')"

t_begin 'base: is the short commit, whatever was typed'
repo="$scratch/log-base"
make_repo "$repo"
short=$(git -C "$repo" rev-parse --short main)
owned "$repo/scripts/run.sh" --affected main >"$scratch/log-base.out" 2>"$scratch/log-base.err"
t_equal 'exit, typed main' 0 "$?" || cat "$scratch/log-base.err" >&2
t_equal 'base:, typed main' "$short" "$(field "$(log_of "$scratch/log-base.err")" base)"
owned "$repo/scripts/run.sh" --affected "$(git -C "$repo" rev-parse main)" >"$scratch/log-base.out" 2>"$scratch/log-base.err"
t_equal 'exit, typed a full SHA' 0 "$?" || cat "$scratch/log-base.err" >&2
t_equal 'base:, typed a full SHA' "$short" "$(field "$(log_of "$scratch/log-base.err")" base)"
# Resolve annotated tags to their commit rather than the tag object. The tag
# persists across fixture reuse, so read its target for the expected value.
if ! git -C "$repo" show-ref --verify --quiet refs/tags/base-tag; then
    git -C "$repo" -c user.name=t -c user.email=t@t tag -a -m base base-tag main ||
        t_fail 'could not create the annotated tag fixture'
fi
owned "$repo/scripts/run.sh" --affected base-tag >"$scratch/log-base.out" 2>"$scratch/log-base.err"
t_equal 'exit, typed an annotated tag' 0 "$?" || cat "$scratch/log-base.err" >&2
t_equal 'base:, typed an annotated tag' "$(git -C "$repo" rev-parse --short 'base-tag^{commit}')" \
    "$(field "$(log_of "$scratch/log-base.err")" base)"
owned "$repo/scripts/run.sh" --affected no-such-base >"$scratch/log-base.out" 2>"$scratch/log-base.err"
t_equal 'base:, typed a base that does not resolve' no-such-base "$(field "$(log_of "$scratch/log-base.err")" base)"

t_begin 'a ceiling kill names the command, not the wrapper'
if have_user_manager; then
    repo="$scratch/ceiling"
    make_repo "$repo"
    owned "$repo/scripts/run.sh" -m 64M -- python3 -c "b = b'x' * (256 << 20)" >"$scratch/ceiling.out" 2>&1
    t_equal 'exit' 137 "$?" || cat "$scratch/ceiling.out" >&2
    t_contains 'the kill is named' 'capped.sh: killed at the 64M ceiling (or by SIGKILL): python3 -c' "$scratch/ceiling.out"
    # Bash's killed-job report names the wrapper as `$0`. The ceiling diagnostic
    # must identify the command instead.
    if grep -F capped.sh: "$scratch/ceiling.out" | grep -Fq tunel-run-wrapper; then
        t_fail "the kill names the wrapper: $(grep -F capped.sh: "$scratch/ceiling.out")"
    fi
else
    t_skip "$current" 'no user manager'
fi

t_begin 'tallies passes and failures'
repo="$scratch/load-tally"
make_repo "$repo"
counter="$scratch/load-tally.count"
: >"$counter"
owned "$repo/scripts/run.sh" --load 4 --cpu 0 --io 0 -- \
    bash -c 'n=$(($(wc -l <"$1") + 1)); echo "$n" >>"$1"; ((n % 2 == 0))' _ "$counter" \
    >"$scratch/load-tally.out" 2>"$scratch/load-tally.err"
t_equal 'exit' 1 "$?" || cat "$scratch/load-tally.err" >&2
t_equal 'run lines' $'run 1/4: FAIL\nrun 2/4: PASS\nrun 3/4: FAIL\nrun 4/4: PASS' \
    "$(sed -n 's/^\(run [0-9]*\/[0-9]*: [A-Z]*\) [0-9]*s$/\1/p' "$scratch/load-tally.out")"
t_equal 'tally' 'load tally: 2 passed, 2 failed of 4' "$(grep '^load tally:' "$scratch/load-tally.out")"
dir=$(log_of "$scratch/load-tally.err")
t_equal 'mode:' load "$(field "$dir" mode)"
t_equal 'load_passed:' 2 "$(field "$dir" load_passed)"
t_equal 'load_failed:' 2 "$(field "$dir" load_failed)"
# Log the requested command so the load-driver wrapper cannot hide what ran.
[[ $(field "$dir" command) == "bash -c "*" _ $(printf %q "$counter")" ]] ||
    t_fail "command: $(field "$dir" command)"
owned "$repo/scripts/run.sh" --load 2 --cpu 0 --io 0 -- true >"$scratch/load-tally.out" 2>"$scratch/load-tally.err"
t_equal 'exit, all passed' 0 "$?" || cat "$scratch/load-tally.err" >&2
t_equal 'tally, all passed' 'load tally: 2 passed, 0 failed of 2' "$(grep '^load tally:' "$scratch/load-tally.out")"
owned "$repo/scripts/run.sh" --load 0 -- true >"$scratch/load-tally.out" 2>&1
t_equal 'exit, --load 0' 2 "$?"
owned "$repo/scripts/run.sh" --load 08 -- true >"$scratch/load-tally.out" 2>&1
t_equal 'exit, --load 08' 2 "$?"
t_contains 'usage, --load 08' 'Usage:' "$scratch/load-tally.out"
owned "$repo/scripts/run.sh" --cpu 2 -- true >"$scratch/load-tally.out" 2>&1
t_equal 'exit, --cpu without --load' 2 "$?"

load_census='IFS=: read -r _ _ cg </proc/self/cgroup
while read -r pid; do
    IFS= read -r -d "" name <"/proc/$pid/cmdline" 2>/dev/null &&
        printf "%s %s %s %s\n" "$name" "$pid" \
            "$(awk "/^PPid:/ { print \$2 }" "/proc/$pid/status" 2>/dev/null)" \
            "$(tr "\0\n" "  " 2>/dev/null <"/proc/$pid/cmdline")"
done <"/sys/fs/cgroup$cg/cgroup.procs" >"$1"'

# Between fork and exec, dd still has its writer parent's name. Exclude
# children of load workers to avoid counting those children as extra workers.
load_workers() {
    awk -v name="$1" 'NR == FNR { if ($1 ~ /^tunel-run-load-/) worker[$2] = 1; next }
        $1 == name && !($3 in worker)' "$2" "$2"
}

t_begin "a writer's dd before its exec is not counted as a worker"
# Use a constructed census because the fork-to-exec interval is nondeterministic.
cat >"$scratch/load-constructed.census" <<'EOF'
bash 100 99 bash -c load_driver
tunel-run-load-cpu 101 100 tunel-run-load-cpu -c echo
tunel-run-load-io 102 100 tunel-run-load-io -c trap tunel-run-load-io /x/tmp/t/run-load/io-0
tunel-run-load-io 103 102 tunel-run-load-io -c trap tunel-run-load-io /x/tmp/t/run-load/io-0
bash 104 100 bash -c census
EOF
t_equal 'io workers' 102 "$(load_workers tunel-run-load-io "$scratch/load-constructed.census" | awk '{ print $2 }')"
t_equal 'cpu workers' 101 "$(load_workers tunel-run-load-cpu "$scratch/load-constructed.census" | awk '{ print $2 }')"

t_begin 'the load workers are running during the command'
if have_user_manager; then
    repo="$scratch/load-workers"
    make_repo "$repo"
    census="$scratch/load-workers.census"
    owned "$repo/scripts/run.sh" --load 1 --cpu 2 --io 1 -- bash -c "$load_census" _ "$census" \
        >"$scratch/load-workers.out" 2>&1
    t_equal 'exit' 0 "$?" || cat "$scratch/load-workers.out" >&2
    t_equal 'cpu workers' 2 "$(load_workers tunel-run-load-cpu "$census" | wc -l)" || cat "$census" >&2
    t_equal 'io workers' 1 "$(load_workers tunel-run-load-io "$census" | wc -l)" || cat "$census" >&2
    t_equal 'the io worker writes under tmp/t/run-load/' "$repo/tmp/t/run-load/io-0" \
        "$(load_workers tunel-run-load-io "$census" | awk '{ print $NF }')"
else
    t_skip "$current" 'no user manager'
fi

t_begin 'the load stops with the run'
if have_user_manager; then
    repo="$scratch/load-stops"
    make_repo "$repo"
    census="$scratch/load-stops.census"
    "${owned_env[@]}" bash "$repo/scripts/run.sh" --load 2 --cpu 1 --io 1 -- bash -c "$load_census" _ "$census" \
        >"$scratch/load-stops.out" 2>"$scratch/load-stops.err" &
    runner=$!
    wait "$runner"
    t_equal 'exit' 0 "$?" || cat "$scratch/load-stops.err" >&2
    state=$(systemctl --user is-active "tunel-run-$runner.scope" 2>/dev/null)
    [[ $state != active && $state != activating ]] || t_fail "tunel-run-$runner.scope is $state"
    for pid in $(awk '$1 ~ /^tunel-run-load-/ { print $2 }' "$census"); do
        if kill -0 "$pid" 2>/dev/null && grep -q tunel-run-load "/proc/$pid/cmdline" 2>/dev/null; then
            t_fail "load worker $pid still runs"
        fi
    done
    [[ -n $(awk '$1 ~ /^tunel-run-load-/ { print $2 }' "$census") ]] || t_fail "no worker in the census: $(cat "$census")"
    t_equal 'left_behind:' '' "$(field "$(log_of "$scratch/load-stops.err")" left_behind)"
else
    t_skip "$current" 'no user manager'
fi

t_begin 'the io writer exits on TERM even when TERM lands as its dd is reaped'
# The writer text is read out of run.sh. A stand-in dd names its writer on a
# fifo and exits at once, and TERM is sent on that signal. A spinning writer
# is bounded by head (SIGPIPE once head has taken its bytes) when it prints,
# and by timeout -s KILL when it spins silently.
writer_dd="$scratch/writer-dd"
mkdir -p "$writer_dd"
cat >"$writer_dd/dd" <<'EOF'
#!/bin/sh
echo "$PPID" >"$TUNEL_TEST_DD_TICK"
EOF
chmod +x "$writer_dd/dd"
eval "$(sed -n "/^    local writer='trap/,/^done'\$/p" "$repo_root/scripts/run.sh" | sed 's/^    local //')"
if [[ ${writer:-} != trap* ]]; then
    t_fail 'no writer text found in scripts/run.sh'
else
    export TUNEL_TEST_DD_TICK="$scratch/writer-tick"
    writer_out="$scratch/writer.out"
    [[ -p $TUNEL_TEST_DD_TICK ]] || mkfifo "$TUNEL_TEST_DD_TICK"
    exec 4<>"$TUNEL_TEST_DD_TICK"
    writer_bad=0
    for ((attempt = 1; attempt <= 200; attempt++)); do
        {
            PATH="$writer_dd:$PATH" timeout -s KILL 5 bash -c "$writer" tunel-run-load-io /dev/null 3>/dev/null 4>&- 2>&1
            echo "status=$?"
        } | head -c 4096 >"$writer_out" &
        read -r writer_pid <&4
        kill -TERM "$writer_pid"
        wait $!
        # A dd that started as the writer stopped may have named it again.
        while read -r -t 0 _ <&4; do read -r _ <&4; done
        if [[ $(<"$writer_out") != status=0 ]]; then
            writer_bad=$((writer_bad + 1))
            t_equal "attempt $attempt output" status=0 "$(head -n 3 "$writer_out")"
            break
        fi
    done
    exec 4>&-
    t_equal 'attempts whose writer did not end in status=0' 0 "$writer_bad"
fi

# Node also rejects -e
# checks outside pwa/ to verify dependency resolution uses that directory.
pf_bin="$scratch/preflight-bin"
mkdir -p "$pf_bin"
cat >"$pf_bin/cargo" <<'EOF'
#!/usr/bin/env bash
[[ $1 == nextest && ${PREFLIGHT_BREAK:-} == nextest ]] && exit 101
[[ $1 == audit && ${PREFLIGHT_BREAK:-} == audit ]] && exit 101
exit 0
EOF
cat >"$pf_bin/node" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$PREFLIGHT_NODE_LOG"
check=''
if [[ $1 == -e ]]; then
    [[ $PWD == */pwa ]] || exit 1
    case $2 in
        *require.resolve*) check=modules ;;
        *webkit*) check=webkit ;;
    esac
elif [[ $1 == pwa/scripts/check-targets.mjs && ${2:-} == --print-browser ]]; then
    check=browser
fi
[[ -n $check && ${PREFLIGHT_BREAK:-} != "$check" ]]
EOF
cat >"$pf_bin/micromamba" <<'EOF'
#!/usr/bin/env bash
[[ ${PREFLIGHT_BREAK:-} != micromamba ]]
EOF
# These prerequisites are checked for presence but never invoked by fixture gates.
for tool in socat python3; do
    printf '#!/bin/bash\nexit 0\n' >"$pf_bin/$tool"
done
chmod +x "$pf_bin/"*

# Announce readiness after setting the stack process's name. Block in a shell
# builtin so stopping the fixture leaves no child.
cat >"$scratch/stack.sh" <<'EOF2'
echo up >"$1"
read -r _ <>"$1.hold"
EOF2
start_stack() {
    fifo "$scratch/$2.up"
    fifo "$scratch/$2.up.hold"
    bash -c 'exec -a "$1" bash "$2" "$3"' _ "$1" "$scratch/stack.sh" "$scratch/$2.up" &
    stack=$!
    t_equal 'stack up' up "$(await "$scratch/$2.up" "$stack")"
}

pf_repo="$scratch/preflight"
make_repo "$pf_repo"
mkdir -p "$pf_repo/pwa/node_modules"

pf() {
    local repo=$1
    shift
    : >"$scratch/pf.node.log"
    PATH="$pf_bin:$PATH" PREFLIGHT_NODE_LOG="$scratch/pf.node.log" bash "$repo/scripts/preflight.sh" "$@" \
        >"$scratch/pf.out" 2>"$scratch/pf.err"
    pf_status=$?
}

pf_expect() {
    local gate=$1 what=$2
    t_equal "exit, $what" 3 "$pf_status" || cat "$scratch/pf.err" >&2
    t_contains "$what" "preflight: $gate: " "$scratch/pf.err"
    t_equal "lines, $what" 1 "$(wc -l <"$scratch/pf.err")"
}

all_gates=(cargo-fmt cargo-clippy cargo-clippy-default registry-closures model-purity unit-claims test-waits
    stack-build cargo-test asr-unit pwa-typecheck pwa-unit pwa-walkthrough pwa-build pwa-targets pwa-device
    npm-audit cargo-audit test-check)

t_begin 'preflight passes silently when everything is there'
pf "$pf_repo" "${all_gates[@]}"
t_equal 'exit' 0 "$pf_status" || cat "$scratch/pf.err" >&2
t_equal 'output' '' "$(cat "$scratch/pf.out" "$scratch/pf.err")"

t_begin 'preflight: cargo nextest'
PREFLIGHT_BREAK=nextest pf "$pf_repo" cargo-test
pf_expect cargo-test nextest

t_begin 'preflight: cargo audit'
mkdir -p "$pf_repo/.github/workflows"
cp "$repo_root/.github/workflows/quality.yml" "$pf_repo/.github/workflows/quality.yml"
PREFLIGHT_BREAK=audit pf "$pf_repo" cargo-audit
pf_expect cargo-audit 'cargo audit'
pinned=$(grep -o 'cargo install cargo-audit --version [^ ]* --locked$' "$repo_root/.github/workflows/quality.yml")
[[ -n $pinned ]] || t_fail 'no pinned cargo-audit install in .github/workflows/quality.yml'
t_contains 'the pinned install' " — $pinned" "$scratch/pf.err"

t_begin 'preflight: a read-only cargo home'
CARGO_HOME="$scratch/ro-cargo" pf "$pf_repo" cargo-fmt
pf_expect cargo-fmt 'cargo home'

t_begin 'preflight: a read-only npm cache'
npm_config_cache="$scratch/ro-npm" pf "$pf_repo" npm-audit
pf_expect npm-audit 'npm cache'

t_begin 'preflight: the test modules'
PREFLIGHT_BREAK=modules pf "$pf_repo" pwa-unit
pf_expect pwa-unit modules

t_begin 'preflight: pwa/node_modules is a symlink'
link_repo="$scratch/preflight-link"
make_repo "$link_repo"
mkdir -p "$link_repo/pwa"
[[ -L $link_repo/pwa/node_modules ]] || ln -s "$pf_repo/pwa/node_modules" "$link_repo/pwa/node_modules"
pf "$link_repo" pwa-walkthrough
pf_expect pwa-walkthrough symlink
t_contains 'the fix removes only the link' ' — unlink pwa/node_modules && npm --prefix pwa ci' "$scratch/pf.err"

t_begin 'preflight: WebKit'
PREFLIGHT_BREAK=webkit pf "$pf_repo" pwa-device
pf_expect pwa-device webkit

t_begin 'preflight: the target check browser'
PREFLIGHT_BREAK=browser pf "$pf_repo" pwa-targets
pf_expect pwa-targets browser

t_begin 'preflight: the asr environment'
PREFLIGHT_BREAK=micromamba pf "$pf_repo" asr-unit
pf_expect asr-unit micromamba
# Repair advice must use the installer's pins because it rejects other Python versions.
pinned=$(grep -o 'create -y -n tunel python=[^ ]* pip=[^ ]*$' "$repo_root/scripts/install-asr.sh")
[[ -n $pinned ]] || t_fail 'no pinned create in scripts/install-asr.sh'
t_contains 'the pinned create' " — micromamba $pinned" "$scratch/pf.err"

t_begin 'preflight runs with HOME unset'
saved_home=$HOME
unset HOME CARGO_HOME npm_config_cache
PREFLIGHT_BREAK=micromamba pf "$pf_repo" cargo-fmt npm-audit asr-unit
export HOME=$saved_home CARGO_HOME="$scratch/cargo-home" npm_config_cache="$scratch/npm-cache"
t_equal 'exit' 3 "$pf_status" || cat "$scratch/pf.err" >&2
if grep -q 'unbound variable' "$scratch/pf.err"; then
    t_fail "unbound: $(cat "$scratch/pf.err")"
fi
t_contains 'a check after the homes still ran' 'preflight: asr-unit: ' "$scratch/pf.err"

t_begin 'a check for an unselected gate is not made'
PREFLIGHT_BREAK=webkit pf "$pf_repo" cargo-test
t_equal 'exit' 0 "$pf_status" || cat "$scratch/pf.err" >&2
t_equal 'node calls' '' "$(cat "$scratch/pf.node.log")"

t_begin 'check-targets --print-browser names the browser and launches nothing'
CHROME_PATH=/bin/true node "$repo_root/pwa/scripts/check-targets.mjs" --print-browser \
    >"$scratch/print-browser.out" 2>&1
t_equal 'exit' 0 "$?"
t_equal 'output' /bin/true "$(cat "$scratch/print-browser.out")"
mkdir -p "$scratch/no-home"
HOME="$scratch/no-home" CHROME_PATH='' node "$repo_root/pwa/scripts/check-targets.mjs" --print-browser \
    >"$scratch/print-browser.out" 2>&1
t_equal 'exit, none found' 1 "$?"
t_contains 'error' 'no Chromium binary found' "$scratch/print-browser.out"

t_begin 'a leftover stack is named and left alone'
repo="$scratch/leftover-stack"
make_repo "$repo"
start_stack "$repo/tmp/t/walkthrough-x/tunneld" leftover-stack
pf "$repo" --leftovers
t_equal 'exit' 3 "$pf_status" || cat "$scratch/pf.err" >&2
t_contains 'named' "preflight: leftover: $stack $repo/tmp/t/walkthrough-x/tunneld" "$scratch/pf.err"
t_contains 'fix' "stop them with: kill $stack" "$scratch/pf.err"
kill -0 "$stack" 2>/dev/null || t_fail "leftover $stack was stopped"
kill "$stack"
wait "$stack" 2>/dev/null
pf "$repo" --leftovers
t_equal 'exit once it is gone' 0 "$pf_status" || cat "$scratch/pf.err" >&2

t_begin "a leftover in a linked worktree's run is found from the main checkout"
repo="$scratch/leftover-main"
make_repo "$repo"
wt="$scratch/leftover-wt"
[[ -d $wt ]] || git -C "$repo" worktree add -q --detach "$wt" main
git -C "$wt" checkout -q --detach main
# Shared scratch must let either checkout detect a worktree's leftover stack.
start_stack "$repo/tmp/t/device-y/tunneld" leftover-wt
pf "$repo" --leftovers
t_equal 'exit, from the main checkout' 3 "$pf_status"
t_contains 'named from the main checkout' "preflight: leftover: $stack " "$scratch/pf.err"
pf "$wt" --leftovers
t_equal 'exit, from the worktree' 3 "$pf_status"
t_contains 'named from the worktree' "preflight: leftover: $stack " "$scratch/pf.err"
kill "$stack"
wait "$stack" 2>/dev/null

list_selected_check() {
    cat >"$1/scripts/check.sh" <<'EOF'
#!/usr/bin/env bash
case ${1:-} in
    --list-selected) printf '%s\n' "$*" >>"${PREFLIGHT_LIST_LOG:-/dev/null}"; printf 'cargo-test\n'; exit 0 ;;
    '') exit 2 ;;
esac
echo "gate ran $*"
EOF
}

t_begin 'a missing prerequisite stops a gate run before the lock'
repo="$scratch/preflight-wired"
make_repo "$repo"
list_selected_check "$repo"
start_holder "$repo" preflight-wired
: >"$scratch/preflight-wired.list"
PATH="$pf_bin:$PATH" PREFLIGHT_BREAK=nextest PREFLIGHT_LIST_LOG="$scratch/preflight-wired.list" \
    owned "$repo/scripts/run.sh" --no-wait --affected main >"$scratch/preflight-wired.out" 2>&1
t_equal 'exit while the lock is held' 3 "$?" || cat "$scratch/preflight-wired.out" >&2
t_contains 'named' 'preflight: cargo-test: ' "$scratch/preflight-wired.out"
t_equal 'selection asked with the run'"'"'s arguments' '--list-selected --affected main' \
    "$(cat "$scratch/preflight-wired.list")"
finish_holder preflight-wired

t_begin 'a selection that fails is reported before the lock'
repo="$scratch/selection-fails"
make_repo "$repo"
cat >"$repo/scripts/check.sh" <<'EOF'
#!/usr/bin/env bash
case ${1:-} in
    --list-selected) printf 'changed against x:\n' >&2; printf 'nothing changed against x; run make check-everything\n' >&2; exit 4 ;;
    '') exit 2 ;;
esac
echo "gate ran $*"
EOF
start_holder "$repo" selection-fails
# Omit --no-wait so mistakenly acquiring the lock produces a waiting line.
# The FIFO watcher reports `exited` when B rejects the selection before waiting.
fifo "$scratch/selection-fails.end"
exec 4<>"$scratch/selection-fails.end"
TUNEL_RUN_WAIT_ANNOUNCE=1 "${owned_env[@]}" bash "$repo/scripts/run.sh" --affected \
    >"$scratch/selection-fails.out" 2>"$scratch/selection-fails.end" &
s=$!
t_equal 'B ended without waiting' exited "$(await_line "$scratch/selection-fails.end" "$s" 'waiting for the test lock')" ||
    kill -TERM "$s"
wait "$s"
t_equal 'exit' 4 "$?"
exec 4<&-
# The FIFO reader discarded earlier stderr. Check the selection diagnostic
# in another run without waiting for the lock.
owned "$repo/scripts/run.sh" --no-wait --affected >"$scratch/selection-fails.out" 2>&1
t_equal 'exit, again' 4 "$?" || cat "$scratch/selection-fails.out" >&2
t_contains 'the gate'"'"'s message' 'nothing changed against x; run make check-everything' "$scratch/selection-fails.out"
if grep -Fq 'waiting for the test lock' "$scratch/selection-fails.out"; then
    t_fail "the run waited for the lock: $(cat "$scratch/selection-fails.out")"
fi
finish_holder selection-fails

t_begin 'a signal after the lock is taken is not reported as one during the wait'
repo="$scratch/locked-signal"
make_repo "$repo"
list_selected_check "$repo"
# Block preflight after lock acquisition to signal the runner before the gate starts.
cat >"$repo/scripts/preflight.sh" <<'EOF'
#!/usr/bin/env bash
[[ ${1:-} == --leftovers ]] || exit 0
exec 3<>"$TEST_RELEASE"
echo started >"$TEST_STARTED"
read -r _ <&3
EOF
fifo "$scratch/locked-signal.started"
fifo "$scratch/locked-signal.release"
TEST_STARTED="$scratch/locked-signal.started" TEST_RELEASE="$scratch/locked-signal.release" \
    "${owned_env[@]}" bash "$repo/scripts/run.sh" --everything >"$scratch/locked-signal.out" 2>&1 &
r=$!
t_equal 'preflight started' started "$(await "$scratch/locked-signal.started" "$r")" || cat "$scratch/locked-signal.out" >&2
# Bash defers the trap until its foreground child returns. Send TERM before
# releasing preflight so the trap executes with the lock held.
kill -TERM "$r"
release "$scratch/locked-signal.release"
wait "$r"
t_equal 'exit' 143 "$?" || cat "$scratch/locked-signal.out" >&2
t_contains 'reported' 'run.sh: interrupted before the command started; nothing ran' "$scratch/locked-signal.out"
if grep -Fq -e 'waiting for the test lock' -e 'gate ran' "$scratch/locked-signal.out"; then
    t_fail "$(cat "$scratch/locked-signal.out")"
fi
owned "$repo/scripts/run.sh" --no-wait -- true >"$scratch/locked-signal.b.out" 2>&1
t_equal 'the lock was released' 0 "$?" || cat "$scratch/locked-signal.b.out" >&2

t_begin 'cargo build jobs are capped at the processors'
repo="$scratch/jobs"
make_repo "$repo"
mkdir -p "$scratch/jobs-bin"
for cpus in 3 64; do
    printf '#!/bin/sh\necho %s\n' "$cpus" >"$scratch/jobs-bin/nproc"
    chmod +x "$scratch/jobs-bin/nproc"
    PATH="$scratch/jobs-bin:$PATH" "${owned_env[@]}" -u CARGO_BUILD_JOBS bash "$repo/scripts/run.sh" -- \
        bash -c 'printf "%s\n" "$CARGO_BUILD_JOBS"' >"$scratch/jobs.out" 2>"$scratch/jobs.err"
    t_equal "exit, $cpus processors" 0 "$?" || cat "$scratch/jobs.err" >&2
    expected=$((cpus < 12 ? cpus : 12))
    t_equal "CARGO_BUILD_JOBS, $cpus processors" "$expected" "$(cat "$scratch/jobs.out")"
done

t_begin 'a leftover stops a gate run under the lock'
repo="$scratch/preflight-leftover"
make_repo "$repo"
list_selected_check "$repo"
start_stack "$repo/tmp/t/walkthrough-z/tunneld" preflight-leftover
PATH="$pf_bin:$PATH" owned "$repo/scripts/run.sh" --everything >"$scratch/preflight-leftover.out" 2>&1
t_equal 'exit' 3 "$?" || cat "$scratch/preflight-leftover.out" >&2
t_contains 'named' "preflight: leftover: $stack " "$scratch/preflight-leftover.out"
if grep -Fq 'gate ran' "$scratch/preflight-leftover.out"; then
    t_fail 'the gate ran beside a leftover stack'
fi
kill -0 "$stack" 2>/dev/null || t_fail "leftover $stack was stopped"
kill "$stack"
wait "$stack" 2>/dev/null
PATH="$pf_bin:$PATH" owned "$repo/scripts/run.sh" --no-wait --everything >"$scratch/preflight-leftover.out" 2>&1
t_equal 'exit once it is gone' 0 "$?" || cat "$scratch/preflight-leftover.out" >&2

t_begin 'an active stack of a lock holder does not fail a waiting run'
if have_user_manager; then
    repo="$scratch/preflight-holder"
    make_repo "$repo"
    list_selected_check "$repo"
    tag=preflight-holder
    fifo "$scratch/$tag.started"
    fifo "$scratch/$tag.release"
    fifo "$scratch/$tag.up"
    fifo "$scratch/$tag.up.hold"
    # Announce A's startup only after the stack execs with its assigned name.
    # Pass that name in the environment so A's command line cannot match the
    # leftover-stack scan.
    cat >"$scratch/$tag.cmd" <<'EOF'
exec 3<>"$RELEASE"
bash -c 'exec -a "$STACK_NAME" bash "$STACK_SH" "$STACK_UP"' &
read -r _ <"$STACK_UP"
echo started >"$STARTED"
read -r _ <&3
EOF
    STACK_NAME="$repo/tmp/t/walkthrough-a/tunneld" STACK_SH="$scratch/stack.sh" STACK_UP="$scratch/$tag.up" STARTED="$scratch/$tag.started" \
        RELEASE="$scratch/$tag.release" "${owned_env[@]}" bash "$repo/scripts/run.sh" --label first -- \
        bash "$scratch/$tag.cmd" >"$scratch/$tag.a.out" 2>&1 &
    a=$!
    t_equal 'A started' started "$(await "$scratch/$tag.started" "$a")" || cat "$scratch/$tag.a.out" >&2
    pf "$repo" --leftovers
    t_equal "A's stack is visible" 3 "$pf_status" || cat "$scratch/pf.err" >&2
    fifo "$scratch/$tag.b.err"
    exec 4<>"$scratch/$tag.b.err"
    PATH="$pf_bin:$PATH" TUNEL_RUN_WAIT_ANNOUNCE=1 "${owned_env[@]}" bash "$repo/scripts/run.sh" --everything \
        >"$scratch/$tag.b.out" 2>"$scratch/$tag.b.err" &
    b=$!
    first=$(await_line "$scratch/$tag.b.err" "$b" 'waiting for the test lock')
    [[ $first == *'waiting for the test lock'* ]] || t_fail "B is not waiting: $first"
    finish_holder "$tag"
    wait "$b"
    t_equal 'B exit' 0 "$?" || cat "$scratch/$tag.b.out" >&2
    exec 4<&-
    t_contains 'B ran its gate' 'gate ran --everything' "$scratch/$tag.b.out"
else
    t_skip "$current" 'no user manager'
fi

# The sweep and the census each get a new repository, so no earlier run's tmp/
# is in play.
fresh_repo() {
    local repo
    repo=$(mktemp -d "$scratch/$1.XXXXXX") || return 1
    make_repo "$repo"
    printf '%s' "$repo"
}

# A gate whose work is the command in TEST_GATE.
gate_check() {
    cat >"$1/scripts/check.sh" <<'EOF'
#!/usr/bin/env bash
case ${1:-} in
    --list-selected) exit 0 ;;
    '') exit 2 ;;
esac
bash -c "$TEST_GATE"
EOF
}

t_begin 'a passing run empties tmp/t/: sockets, read-only directories and hard links'
# The socket is bound by a relative name, so a long checkout path cannot
# exceed the 108-byte bound.
repo=$(fresh_repo sweep-pass)
# A hard link to a file outside, as install-fixtures links the build's tunneld.
outside="$repo.linked"
printf 'build\n' >"$outside"
chmod 0555 "$outside"
owned "$repo/scripts/run.sh" -- bash -c '
    mkdir -p "$1/tmp/t/x/ro" && printf x >"$1/tmp/t/x/ro/f" && chmod 0500 "$1/tmp/t/x/ro" &&
        ln "$2" "$1/tmp/t/x/link" &&
        (cd "$1/tmp/t/x" && python3 -c "import socket; socket.socket(socket.AF_UNIX).bind(\"s\")")' \
    _ "$repo" "$outside" >"$repo.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$repo.out" >&2
t_equal 'what tmp/t/ holds' '' "$(find "$repo/tmp/t" -mindepth 1 2>&1)"
t_equal "the linked file's mode" 555 "$(stat -c %a "$outside")"

t_begin "a failed run keeps tmp/t/ and the next run's start empties it"
repo=$(fresh_repo sweep-fail)
owned "$repo/scripts/run.sh" -- bash -c 'mkdir -p "$1/tmp/t/x" && : >"$1/tmp/t/x/f"; exit 1' _ "$repo" \
    >"$repo.out" 2>&1
t_equal 'exit' 1 "$?" || cat "$repo.out" >&2
[[ -e $repo/tmp/t/x/f ]] || t_fail 'the failed run lost its scratch'
owned "$repo/scripts/run.sh" -- bash -c '[[ ! -e $1/tmp/t/x ]]' _ "$repo" >"$repo.out" 2>&1
t_equal 'exit of a command that finds tmp/t/x gone' 0 "$?" || cat "$repo.out" >&2

t_begin 'a nested run sweeps nothing and takes no census'
repo=$(fresh_repo sweep-nested)
owned "$repo/scripts/run.sh" -- bash -c '
    mkdir -p "$2/tmp/t/n" && : >"$2/tmp/stray"
    bash "$1" -- true >"$3" 2>&1
    [[ -d $2/tmp/t/n ]] && echo "tmp/t/n kept"' _ "$repo/scripts/run.sh" "$repo" "$repo.inner" \
    >"$repo.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$repo.out" >&2
t_contains 'the inner run swept nothing' 'tmp/t/n kept' "$repo.out"
if grep -Fq 'left in tmp/' "$repo.inner"; then
    t_fail "the inner run took a census: $(cat "$repo.inner")"
fi

t_begin "a run in a linked worktree sweeps the common checkout's tmp/t/"
repo=$(fresh_repo sweep-common)
wt="$repo-wt"
git -C "$repo" worktree add -q --detach "$wt" main
mkdir -p "$repo/tmp/t" "$wt/tmp/t"
: >"$repo/tmp/t/planted"
: >"$wt/tmp/t/own"
owned "$wt/scripts/run.sh" -- true >"$repo.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$repo.out" >&2
[[ ! -e $repo/tmp/t/planted ]] || t_fail "the common checkout's tmp/t/planted remains"
[[ ! -e $wt/tmp/t/own ]] || t_fail "the worktree's tmp/t/own remains"

t_begin 'tmp/t as a symlink is refused and what it points at is untouched'
repo=$(fresh_repo sweep-symlink)
mkdir -p "$repo.outside" "$repo/tmp"
: >"$repo.outside/keep"
ln -s "$repo.outside" "$repo/tmp/t"
owned "$repo/scripts/run.sh" -- bash -c 'echo the command ran' >"$repo.out" 2>&1
status=$?
[[ $status -ne 0 ]] || t_fail "a symlinked tmp/t ran with exit 0: $(cat "$repo.out")"
t_contains 'refusal' "$repo/tmp/t is a symlink" "$repo.out"
[[ -e $repo.outside/keep ]] || t_fail 'the directory the symlink points at was emptied'
if grep -Fq 'the command ran' "$repo.out"; then
    t_fail 'the command ran beside a symlinked tmp/t'
fi

t_begin 'a gate that creates only kept names passes'
repo=$(fresh_repo census-kept)
gate_check "$repo"
TEST_GATE='mkdir -p "$TEST_ROOT/tmp/device" "$TEST_ROOT/tmp/mamba-cache" "$TEST_ROOT/tmp/scratch/sim"' TEST_ROOT=$repo \
    owned "$repo/scripts/run.sh" --everything >"$repo.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$repo.out" >&2
[[ -d $repo/tmp/device && -d $repo/tmp/mamba-cache && -d $repo/tmp/scratch/sim ]] ||
    t_fail 'the gate did not create the kept names'
if grep -Fq 'left in tmp/' "$repo.out"; then
    t_fail "a kept name was counted: $(cat "$repo.out")"
fi

t_begin 'a new name in tmp/ fails every gate run while it remains, and only reports otherwise'
repo=$(fresh_repo census-stray)
gate_check "$repo"
TEST_GATE='mkdir -p "$TEST_ROOT/tmp" && : >"$TEST_ROOT/tmp/stray"' TEST_ROOT=$repo \
    owned "$repo/scripts/run.sh" --everything >"$repo.out" 2>&1
t_equal 'exit, the gate that wrote it' 1 "$?" || cat "$repo.out" >&2
t_contains 'named, the gate that wrote it' 'left in tmp/: stray' "$repo.out"
TEST_GATE=true owned "$repo/scripts/run.sh" --everything >"$repo.out" 2>&1
t_equal 'exit, the next gate' 1 "$?" || cat "$repo.out" >&2
t_contains 'named, the next gate' 'left in tmp/: stray' "$repo.out"
owned "$repo/scripts/run.sh" -- bash -c 'mkdir -p "$1/tmp" && : >"$1/tmp/stray"' _ "$repo" >"$repo.out" 2>&1
t_equal 'exit, a command run' 0 "$?" || cat "$repo.out" >&2
t_contains 'named, a command run' 'left in tmp/: stray' "$repo.out"

t_begin 'a census that cannot list tmp/ fails a gate run and is reported by others'
repo=$(fresh_repo census-unlisted)
gate_check "$repo"
mkdir -p "$repo/tmp"
# Search without read: tmp/t can still be looked up, tmp/ cannot be listed.
chmod 0300 "$repo/tmp"
TEST_GATE=true owned "$repo/scripts/run.sh" --everything >"$repo.out" 2>&1
t_equal 'exit, a gate run' 1 "$?" || cat "$repo.out" >&2
t_contains 'reported, a gate run' "could not list $repo/tmp/; the census is incomplete" "$repo.out"
owned "$repo/scripts/run.sh" -- true >"$repo.out" 2>&1
t_equal 'exit, a command run' 0 "$?" || cat "$repo.out" >&2
t_contains 'reported, a command run' "could not list $repo/tmp/; the census is incomplete" "$repo.out"
chmod 0700 "$repo/tmp"

t_begin 'an uncapped run whose writer survives it is not swept'
repo=$(fresh_repo sweep-survivor)
fifo "$repo.ready"
fifo "$repo.release"
# The writer holds the release fifo open before it writes, then names itself.
survivor_cmd='( exec 3<>"$2"; mkdir -p "$1/tmp/t/w" && echo w >"$1/tmp/t/w/f"; echo "$BASHPID" >"$3"; read -r _ <&3 ) &
read -r writer <"$3"
echo "writer $writer"'
XDG_RUNTIME_DIR=/nonexistent DBUS_SESSION_BUS_ADDRESS='' TUNEL_RUN_ALLOW_UNCAPPED=1 \
    owned "$repo/scripts/run.sh" -- bash -c "$survivor_cmd" _ "$repo" "$repo.release" "$repo.ready" \
    >"$repo.out" 2>&1
t_equal 'exit' 0 "$?" || cat "$repo.out" >&2
writer=$(sed -n 's/^writer //p' "$repo.out")
t_contains 'the survivor is named' "left behind: $writer" "$repo.out"
t_contains 'the skip is said' 'tmp/t/ was not swept' "$repo.out"
[[ -e $repo/tmp/t/w/f ]] || t_fail "the survivor's file was swept"
release "$repo.release"
[[ -z $writer ]] || tail --pid="$writer" -f /dev/null

t_begin 'scratch the sweep cannot remove fails the run'
repo=$(fresh_repo sweep-stuck)
# No unprivileged way makes a file its owner cannot remove once every
# directory is u+rwx, so a stand-in find refuses to delete a tree holding a
# file named undeletable, as the kernel would refuse an immutable one.
real_find=$(command -v find)
mkdir -p "$repo.bin"
cat >"$repo.bin/find" <<EOF
#!/usr/bin/env bash
for arg; do
    if [[ \$arg == -delete && -n \$("$real_find" "\$1" -name undeletable -print -quit) ]]; then
        printf "find: cannot delete '%s/undeletable': Operation not permitted\n" "\$1" >&2
        exit 1
    fi
done
exec "$real_find" "\$@"
EOF
chmod +x "$repo.bin/find"
PATH="$repo.bin:$PATH" owned "$repo/scripts/run.sh" -- bash -c 'mkdir -p "$1/tmp/t" && : >"$1/tmp/t/undeletable"' \
    _ "$repo" >"$repo.out" 2>&1
status=$?
[[ $status -ne 0 ]] || t_fail "the run exited 0: $(cat "$repo.out")"
t_contains 'the path is named' "$repo/tmp/t/undeletable" "$repo.out"

if [[ $failures -gt 0 ]]; then
    printf 'test-run: FAIL (%d)\n' "$failures" >&2
    exit 1
fi
printf 'test-run: PASS\n'

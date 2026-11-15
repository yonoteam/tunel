#!/usr/bin/env bash
# smoke-resident.sh — prove the stop guarantee against real residents.
#
# Residents are user units in the *operator's own* systemd instance (see
# `crates/tunel-cp/src/launcher.rs`): launching and stopping one needs no root
# and no polkit rule, because a caller's own manager already owns the units it
# creates. Everything below therefore runs as whichever unprivileged user
# invokes this script, against that user's own `--user` manager — the same
# account, and the same privilege level, a phone's stop request ultimately
# exercises through the control plane. `smoke-root.sh` covers the two things
# that need root and a live network interface (WireGuard enrollment, the
# nftables ruleset); nothing here needs either, so it stays out of that
# script and out from behind its password prompt. That is the whole point:
# the evidence for the stop guarantee — that a wedged or forking resident is
# actually killed, and that a resident too weakly confined refuses to run at
# all — should be reproducible by anyone, at any time, without asking anyone
# for a password.
#
# Usage (from the repo root, after `cargo build`):
#
#     bash ./smoke-resident.sh
#     bash ./smoke-resident.sh --resource-slice
# The disposable slice mode uses RESOURCE_TEST_SLICE (default: a unique
# tunel-smoke-resource-<pid>.slice). It never configures the production slice.
#
# Env: TUNEL_CP_BIN, TUNEL_RESIDENT_BIN (default to the debug build under
#      target/), SCRATCH (default: a fresh mktemp -d).
#      PRESERVE_SCRATCH=1 requires SCRATCH and retains all files and canaries.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CP="${TUNEL_CP_BIN:-$SCRIPT_DIR/target/debug/tunel-cp}"
RESIDENT_BIN="${TUNEL_RESIDENT_BIN:-$SCRIPT_DIR/target/debug/tunel-resident}"
FIXTURES="$SCRIPT_DIR/crates/tunel-cp/tests/fixtures"
FAILURES=0
CHECKS=0

pass() { CHECKS=$((CHECKS + 1)); echo "  ok   $1"; }
fail() { CHECKS=$((CHECKS + 1)); FAILURES=$((FAILURES + 1)); echo "  FAIL $1"; }
skip() { echo "  skip $1"; }
check() { # check <description> <haystack> <needle>
    if printf '%s' "$2" | grep -qF -- "$3"; then pass "$1"; else
        fail "$1"
        echo "       expected to find: $3"
        echo "       in: $2" | head -20
    fi
}
refute() { # refute <description> <haystack> <needle>
    if printf '%s' "$2" | grep -qF -- "$3"; then
        fail "$1"
        echo "       did not expect: $3"
    else pass "$1"; fi
}

check_exact() { # check_exact <description> <actual> <expected>
    if [ "$2" = "$3" ]; then pass "$1"; else
        fail "$1"
        echo "       expected: $3"
        echo "       actual: $2"
    fi
}

resource_slice_smoke() (
    local test_slice="${RESOURCE_TEST_SLICE:-tunel-smoke-resource-$$.slice}"
    [[ "$test_slice" =~ ^tunel-smoke-resource-[a-z0-9]+\.slice$ ]] || {
        echo 'error: test slice must be tunel-smoke-resource-<lowercase letters/digits>.slice' >&2; return 1;
    }
    local cp_group cp_pid load scratch slice_group one_group two_group before after
    local one="tunel-smoke-resource-$$-one.service" two="tunel-smoke-resource-$$-two.service"
    systemctl --user show-environment >/dev/null
    load="$(systemctl --user show "$test_slice" --property=ActiveState --value)"
    [ "$load" = inactive ] && [ -z "$(systemctl --user show "$test_slice" --property=DropInPaths --value)" ] || { echo "error: $test_slice already exists; use a fresh name" >&2; return 1; }
    cp_group="$(systemctl --user show tunel-cp.service --property=ControlGroup --value)"
    cp_pid="$(systemctl --user show tunel-cp.service --property=MainPID --value)"
    [ -n "$cp_group" ] && [ "${cp_pid:-0}" -gt 0 ] || { echo 'error: a running tunel-cp.service is required for the sibling check' >&2; return 1; }
    mkdir -p "$SCRIPT_DIR/tmp"
    scratch="$(mktemp -d "$SCRIPT_DIR/tmp/resource-slice.XXXXXX")"
    # Stop only these unique test units. Retain scratch and runtime properties
    # for inspection; systemd removes runtime properties on the next reboot.
    trap 'systemctl --user stop "$one" "$two" "$test_slice" >/dev/null 2>&1 || true; echo "resource smoke scratch retained: $scratch"' EXIT
    systemctl --user set-property --runtime "$test_slice" MemoryMax=64M MemorySwapMax=0 CPUQuota=50%
    local fixture='import os,resource,sys,time
resource.setrlimit(resource.RLIMIT_AS,(96*1024*1024,96*1024*1024))
deadline=time.monotonic()+15
while not os.path.exists(sys.argv[1]):
 if time.monotonic()>deadline: sys.exit(2)
 time.sleep(.02)
x=bytearray(40*1024*1024)
time.sleep(15)'
    for unit in "$one" "$two"; do
        systemd-run --user --unit="$unit" --slice="$test_slice" --property=Type=exec \
            --property=MemoryMax=128M --property=MemorySwapMax=0 --property=TasksMax=16 \
            --property=RuntimeMaxSec=30 --property=OOMScoreAdjust=1000 \
            /usr/bin/python3 -c "$fixture" "$scratch/allocate"
    done
    slice_group="$(systemctl --user show "$test_slice" --property=ControlGroup --value)"
    one_group="$(systemctl --user show "$one" --property=ControlGroup --value)"
    two_group="$(systemctl --user show "$two" --property=ControlGroup --value)"
    [ "$one_group" = "$slice_group/$one" ] && [ "$two_group" = "$slice_group/$two" ] && pass 'two synthetic units share the disposable parent' || fail 'two synthetic units share the disposable parent'
    for unit in "$one" "$two"; do
        local pid
        pid="$(systemctl --user show "$unit" --property=MainPID --value)"
        check "$unit is actually in the test cgroup" "$(<"/proc/$pid/cgroup")" "$slice_group/$unit"
    done
    case "$cp_group/" in "$slice_group/"*) fail 'tunel-cp is outside the disposable parent';; *) pass 'tunel-cp is outside the disposable parent';; esac
    check_exact 'slice memory wall is the disposable 64 MiB' "$(<"/sys/fs/cgroup$slice_group/memory.max")" '67108864'
    check_exact 'slice swap is disabled' "$(<"/sys/fs/cgroup$slice_group/memory.swap.max")" '0'
    check_exact 'aggregate CPU quota is enforced on the parent' "$(<"/sys/fs/cgroup$slice_group/cpu.max")" '50000 100000'
    before="$(awk '$1 == "oom_kill" {print $2}' "/sys/fs/cgroup$slice_group/memory.events")"
    touch "$scratch/allocate"
    after="$before"
    for _ in $(seq 1 150); do
        after="$(awk '$1 == "oom_kill" {print $2}' "/sys/fs/cgroup$slice_group/memory.events")"
        [ "$after" -gt "$before" ] && break
        sleep 0.1
    done
    [ "$after" -gt "$before" ] && pass 'combined bounded allocations trip the shared wall' || fail 'combined bounded allocations trip the shared wall'
    [ "$(systemctl --user show tunel-cp.service --property=MainPID --value)" = "$cp_pid" ] && kill -0 "$cp_pid" && pass 'the same control-plane process survived' || fail 'the same control-plane process survived'
    echo "resource slice smoke: $CHECKS checks, $FAILURES failures"
    [ "$FAILURES" -eq 0 ]
)

if [ "${1:-}" = --resource-slice ]; then
    resource_slice_smoke
    exit $?
fi
[ "$#" -eq 0 ] || { echo 'usage: smoke-resident.sh [--resource-slice]' >&2; exit 1; }

[ "$(id -u)" -ne 0 ] || { echo "error: run this as the operator account, not root — residents are user units and need none" >&2; exit 1; }
[ -x "$CP" ] || { echo "error: $CP is not executable (cargo build first, or set TUNEL_CP_BIN)" >&2; exit 1; }
[ -x "$RESIDENT_BIN" ] || { echo "error: $RESIDENT_BIN is not executable (cargo build first, or set TUNEL_RESIDENT_BIN)" >&2; exit 1; }
for t in systemctl journalctl jq pgrep; do
    command -v "$t" >/dev/null 2>&1 || { echo "error: $t is required" >&2; exit 1; }
done
systemctl --user show-environment >/dev/null 2>&1 || {
    echo "error: no reachable --user systemd manager for this account (needs a login session or \`loginctl enable-linger $(id -un)\`)" >&2
    exit 1
}

PRESERVE_SCRATCH="${PRESERVE_SCRATCH:-0}"
if [ "$PRESERVE_SCRATCH" = "1" ] && [ -z "${SCRATCH:-}" ]; then
    echo "error: PRESERVE_SCRATCH=1 requires an explicit SCRATCH path" >&2
    exit 1
fi
if [ -z "${SCRATCH:-}" ]; then
    # Deliberately not system /tmp: a resident unit also sets `PrivateTmp=yes`
    # (see `systemd_run_argv`), which replaces /tmp with a private, empty
    # tmpfs before `ReadWritePaths=` is applied. A project directory that
    # itself lived under /tmp would then bind onto a path that private tmpfs
    # never had, and the unit would fail with `226/NAMESPACE` for a reason
    # that has nothing to do with confinement. Kept under the repo instead,
    # which no resident's `PrivateTmp` ever touches.
    mkdir -p "$SCRIPT_DIR/tmp"
    SCRATCH="$(mktemp -d "$SCRIPT_DIR/tmp/smoke-resident.XXXXXX")"
fi
SERVE_PID=""
LINK_PID=""
STARTED_UNITS=()

cleanup() {
    # Best-effort: every case is expected to leave its own resident stopped,
    # this is only a backstop against a failure partway through a case.
    for u in "${STARTED_UNITS[@]:-}"; do
        [ -n "$u" ] || continue
        systemctl --user kill --signal=SIGKILL --kill-whom=all "$u" >/dev/null 2>&1 || true
        systemctl --user reset-failed "$u" >/dev/null 2>&1 || true
    done
    [ -z "$SERVE_PID" ] || kill "$SERVE_PID" >/dev/null 2>&1 || true
    [ -z "$LINK_PID" ] || kill "$LINK_PID" >/dev/null 2>&1 || true
    if [ "$PRESERVE_SCRATCH" = "1" ]; then
        echo "preserved smoke scratch: $SCRATCH"
        if compgen -G "$HOME/.tunel-smoke-escape-canary-*" >/dev/null; then
            printf '%s\n' "$HOME"/.tunel-smoke-escape-canary-*
        else
            echo "no escaped canary was found under $HOME"
        fi
    else
        rm -rf "$SCRATCH"
    fi
}
trap cleanup EXIT

PROJ="$SCRATCH/proj"
mkdir -p "$PROJ"
echo "do the thing" > "$PROJ/mandate.md"
CFG="$SCRATCH/cp.toml"
cat > "$CFG" <<EOF
registry_path = "$SCRATCH/registry.json"
store_dir = "$SCRATCH/traces"
adapter_socket = "$SCRATCH/adapter.sock"
tunnel_socket = "$SCRATCH/cp.sock"
resident_bin = "$RESIDENT_BIN"
claude_bin = "$FIXTURES/fake-claude.sh"
heartbeat_ms = 500
EOF

set_claude_bin() { sed -i "s#^claude_bin = .*#claude_bin = \"$1\"#" "$CFG"; }

LINK_LOG="$SCRATCH/link.jsonl"
# Stands in for `tunneld`, which is what binds the control plane's end of the
# link and what a push notification is handed to. Without something on that
# socket a notification is only ever queued, so the one case below that is
# about a notification could not tell "sent" from "never produced". Optional
# on purpose: everything else here works whether or not it is running, and
# nothing in the product needs python.
if command -v python3 >/dev/null 2>&1; then
    python3 -c '
import socket, sys
path, out = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(path)
s.listen(1)
with open(out, "wb", buffering=0) as f:
    while True:
        conn, _ = s.accept()
        while True:
            chunk = conn.recv(65536)
            if not chunk:
                break
            f.write(chunk)
        conn.close()
' "$SCRATCH/cp.sock" "$LINK_LOG" >/dev/null 2>&1 &
    LINK_PID=$!
    for _ in $(seq 1 50); do
        [ -S "$SCRATCH/cp.sock" ] && break
        sleep 0.1
    done
fi

# A one-shot `start`/`stop` never binds the adapter socket (see `Cp::open`'s
# doc comment) — that is deliberate, so it cannot collide with a running
# daemon's singleton guard. It also means one has to actually be running for
# a resident's shim to have anything to connect to: `tunel-resident` dials
# the adapter socket before it execs `claude_bin` at all, and exits
# immediately if nothing answers. Every case below needs that connection —
# it is what lets the registry learn a session id, which the interrupt case
# depends on entirely — so `tunel-cp serve` runs in the background for the
# whole script, the same way it would in production.
"$CP" --config "$CFG" serve >"$SCRATCH/serve.log" 2>&1 &
SERVE_PID=$!
for _ in $(seq 1 50); do
    [ -S "$SCRATCH/adapter.sock" ] && break
    sleep 0.1
done
[ -S "$SCRATCH/adapter.sock" ] || {
    echo "error: tunel-cp serve did not bind its adapter socket" >&2
    cat "$SCRATCH/serve.log" >&2
    exit 1
}

run_cp() { # run_cp <args...> — sets LAST_OUT, LAST_ERR, LAST_RC
    local rc
    set +e
    LAST_OUT="$("$CP" --config "$CFG" "$@" 2>"$SCRATCH/err.tmp")"
    rc=$?
    set -e
    LAST_ERR="$(cat "$SCRATCH/err.tmp")"
    LAST_RC=$rc
}

# Waits for the registry to show a session id for a model — the daemon sets
# this the moment the resident's shim reports the harness's init record, so
# this is what confirms the shim actually connected and the harness actually
# ran, not just that `start` returned.
wait_for_session() { # wait_for_session <model_id>
    for _ in $(seq 1 50); do
        local sid
        sid="$(jq -r --arg id "$1" '.[$id].session_id // empty' "$SCRATCH/registry.json" 2>/dev/null)"
        [ -n "$sid" ] && { printf '%s' "$sid"; return 0; }
        sleep 0.1
    done
    return 1
}

registry_state() { jq -r --arg id "$1" '.[$id].state // "missing"' "$SCRATCH/registry.json" 2>/dev/null; }

# Whether a push notification about a model has reached the link. The daemon
# queues these the instant it decides a session has ended, so a spurious one is
# just as observable as a missing one — which is the point: `handoff` and
# `stop --interrupt` run in a *different process* from the daemon watching the
# resident die, and neither may be announced to the phone as the session
# ending.
notified() { # notified <model_id>
    [ -n "$LINK_PID" ] || return 1
    grep -F '"op":"notify"' "$LINK_LOG" 2>/dev/null | grep -qF "$1"
}
wait_for_notify() { # wait_for_notify <model_id>
    for _ in $(seq 1 50); do
        notified "$1" && return 0
        sleep 0.1
    done
    return 1
}

echo "== 1. confinement: a resident whose mount namespace cannot be built refuses to start"
# This also decides how much of the rest of this script can run for real: a
# resident that is refused here never becomes a process, so nothing below —
# the cooperative, wedged and forking stop cases, and the interrupt case —
# has anything to launch against. What each of those needs is a host where
# the operator's user manager can build a mount namespace at all; whether
# that is true is exactly what this case determines, empirically, rather
# than by reading the host's config out of band.
set_claude_bin "$FIXTURES/fake-claude.sh"
run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
NS_OK=0
COOP_ID=""
if [ "$LAST_RC" -eq 0 ]; then
    NS_OK=1
    COOP_ID="$LAST_OUT"
    STARTED_UNITS+=("resident-$COOP_ID.service")
    pass "this host permits the mount namespace; a resident started (checked for genuine confinement in case 4)"
else
    check "refuses to start rather than run unconfined" "$LAST_ERR" "cannot build a mount namespace"
    check "names the remedy" "$LAST_ERR" "fix with"
    skip "cases 2, 3, 5 and the second half of case 4: this host's user manager cannot build a mount namespace (kernel.apparmor_restrict_unprivileged_userns, or an equivalent AppArmor restriction), so no resident can be launched to stop at all"
fi

if [ "$NS_OK" -eq 1 ]; then
    echo
    echo "== 2. a cooperative resident is stopped and confirmed gone, quickly"
    wait_for_session "$COOP_ID" >/dev/null || fail "the cooperative resident never reported a session id"
    began=$(date +%s%N)
    run_cp stop "$COOP_ID"
    ended=$(date +%s%N)
    elapsed=$(( (ended - began) / 1000000 ))
    if [ "$LAST_OUT" = "stopped" ]; then
        pass "cooperative resident stopped in ${elapsed}ms (result=$LAST_OUT)"
    else
        fail "cooperative resident: result=$LAST_OUT elapsed=${elapsed}ms"
    fi
    if [ "$elapsed" -lt 1000 ]; then
        pass "cooperative resident stopped in under a second (${elapsed}ms)"
    else
        fail "cooperative resident took ${elapsed}ms, at or over the 1s bar"
    fi
    if pgrep -f "$FIXTURES/fake-claude.sh" >/dev/null 2>&1; then
        fail "cooperative resident left a process behind"
    else
        pass "cooperative resident left nothing behind"
    fi

    echo
    echo "== 2b. residents in distinct directories get isolated private relays and adapter identities"
    RELAY_PROJ_B="$SCRATCH/relay-proj-b"
    mkdir -p "$RELAY_PROJ_B"
    printf '%s\n' "do the thing" > "$RELAY_PROJ_B/mandate.md"
    set_claude_bin "$FIXTURES/idle-claude.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the first relay-isolation resident did not start: $LAST_ERR"
    else
        RELAY_A="$LAST_OUT"
        STARTED_UNITS+=("resident-$RELAY_A.service")
        wait_for_session "$RELAY_A" >/dev/null || fail "the first relay-isolation resident never reported its session id"
        RELAY_A_PID="$(systemctl --user show --property=MainPID --value "resident-$RELAY_A.service")"
        printf '%s\n' "$RELAY_A_PID" > "$RELAY_PROJ_B/relay-peer.pid"
        printf '%s\n' "$RELAY_A" > "$RELAY_PROJ_B/relay-peer-model"
        printf '%s\n' "$SCRATCH/adapter.sock" > "$RELAY_PROJ_B/adapter.path"

        set_claude_bin "$FIXTURES/relay-isolation-claude.sh"
        run_cp start --dir "$RELAY_PROJ_B" --mandate "$RELAY_PROJ_B/mandate.md"
        if [ "$LAST_RC" -ne 0 ]; then
            fail "the second relay-isolation resident did not start: $LAST_ERR"
        else
            RELAY_B="$LAST_OUT"
            STARTED_UNITS+=("resident-$RELAY_B.service")
            RELAY_B_PID="$(systemctl --user show --property=MainPID --value "resident-$RELAY_B.service")"
            if [ "$RELAY_A" != "$RELAY_B" ]; then
                pass "residents in distinct directories received distinct model ids ($RELAY_A, $RELAY_B)"
            else
                fail "residents in distinct directories claimed the same model id"
            fi
            if [ "$RELAY_B_PID" -gt 0 ] && systemctl --user is-active --quiet "resident-$RELAY_B.service"; then
                pass "both isolated resident units are live with distinct MainPIDs ($RELAY_A_PID, $RELAY_B_PID)"
            else
                fail "the second isolated resident unit did not remain active"
            fi
            probe="$RELAY_PROJ_B/relay-probe.json"
            for _ in $(seq 1 50); do
                [ -s "$probe" ] && break
                sleep 0.1
            done
            if [ -s "$probe" ] && jq -e '.own_socket_exists == true' "$probe" >/dev/null; then
                pass "a resident harness can see its own private relay socket"
            else
                fail "the second resident did not observe its own relay socket"
            fi
            if [ -s "$probe" ] && jq -e '.own_socket_mode == "0o600"' "$probe" >/dev/null; then
                pass "the private relay socket is owner-only"
            else
                fail "the relay socket did not report mode 0600"
            fi
            if [ -s "$probe" ] && jq -e '.other_resident_socket_visible == false and .other_resident_opened_socket == false' "$probe" >/dev/null; then
                pass "the first unit's same-named private relay is unavailable inside its sibling's namespace"
            else
                fail "a sibling resident could access or could not verify isolation from the first relay"
            fi
            if [ -s "$probe" ] && jq -e '.forged_adapter_hello_rejected == true' "$probe" >/dev/null; then
                pass "the adapter closed a child-process Hello that forged the first resident's identity"
            else
                fail "the adapter did not prove rejection of the forged MainPID identity"
            fi
            if systemctl --user is-active --quiet "resident-$RELAY_A.service" \
                && [ "$(registry_state "$RELAY_A")" = "running" ] \
                && [ "$(jq -r --arg id "$RELAY_A" '.[$id].session_id // empty' "$SCRATCH/registry.json")" = "idle-session-1" ]; then
                pass "the forged Hello neither replaced nor demoted the first resident's registration"
            else
                fail "the forged Hello affected the first resident's unit or registration"
            fi
            run_cp stop "$RELAY_B" || true
        fi
        run_cp stop "$RELAY_A" || true
    fi

    echo
    echo "== 3. a wedged resident — suspended, unresponsive to anything the harness contract can deliver — is stopped just as fast"
    set_claude_bin "$FIXTURES/wedged-resident.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "wedged resident did not start: $LAST_ERR"
    else
        wid="$LAST_OUT"
        STARTED_UNITS+=("resident-$wid.service")
        wait_for_session "$wid" >/dev/null || fail "the wedged resident never reported a session id"
        # Give the fixture a moment to actually reach `kill -STOP $$` before
        # the stop is timed, so the measurement is against a genuinely
        # suspended process, not a race with its own startup.
        sleep 0.3
        began=$(date +%s%N)
        run_cp stop "$wid"
        ended=$(date +%s%N)
        elapsed=$(( (ended - began) / 1000000 ))
        if [ "$LAST_OUT" = "stopped" ]; then
            pass "wedged resident stopped in ${elapsed}ms (result=$LAST_OUT)"
        else
            fail "wedged resident: result=$LAST_OUT elapsed=${elapsed}ms"
        fi
        if [ "$elapsed" -lt 1000 ]; then
            pass "wedged resident stopped in under a second (${elapsed}ms) — a signal delivered to a stopped process still lands via SIGKILL"
        else
            fail "wedged resident took ${elapsed}ms, at or over the 1s bar"
        fi
        if pgrep -f "$FIXTURES/wedged-resident.sh" >/dev/null 2>&1; then
            fail "wedged resident left a process behind"
        else
            pass "wedged resident left nothing behind"
        fi
    fi

    echo
    echo "== 4. a forking resident is stopped with nothing left behind"
    set_claude_bin "$FIXTURES/forkbomb-resident.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "forking resident did not start: $LAST_ERR"
    else
        fid="$LAST_OUT"
        funit="resident-$fid.service"
        STARTED_UNITS+=("$funit")
        wait_for_session "$fid" >/dev/null || fail "the forking resident never reported a session id"
        # Let it fork a handful of children before the stop, so the kill has
        # more than the top process to reach.
        sleep 1
        cg="$(systemctl --user show "$funit" --property=ControlGroup --value 2>/dev/null)"
        before_pids=""
        if [ -n "$cg" ] && [ -r "/sys/fs/cgroup$cg/cgroup.procs" ]; then
            before_pids="$(cat "/sys/fs/cgroup$cg/cgroup.procs" 2>/dev/null)"
        fi
        n_before=$(printf '%s\n' "$before_pids" | grep -c . || true)
        if [ "$n_before" -ge 2 ]; then
            pass "the forking resident had $n_before processes in its cgroup before the stop"
        else
            fail "only $n_before process(es) were in the forking resident's cgroup before the stop; the fixture may not have had time to fork (or the cgroup could not be read)"
        fi

        began=$(date +%s%N)
        run_cp stop "$fid"
        ended=$(date +%s%N)
        elapsed=$(( (ended - began) / 1000000 ))
        if [ "$LAST_OUT" = "stopped" ]; then
            pass "forking resident stopped in ${elapsed}ms (result=$LAST_OUT)"
        else
            fail "forking resident: result=$LAST_OUT elapsed=${elapsed}ms"
        fi
        if [ "$elapsed" -lt 1000 ]; then
            pass "forking resident stopped in under a second (${elapsed}ms)"
        else
            fail "forking resident took ${elapsed}ms, at or over the 1s bar"
        fi

        # The strong assertion: every specific pid that was in the cgroup
        # before the stop is gone afterward — not just the top-level script,
        # which is all a plain `pgrep -f forkbomb-resident.sh` would catch,
        # but the `sleep 300` descendants it spawned, which do not carry the
        # fixture's path in their own argv at all. Only the cgroup-wide
        # freeze-kill-thaw reaches those.
        alive=0
        for pid in $before_pids; do
            kill -0 "$pid" 2>/dev/null && alive=$((alive + 1))
        done
        if [ "$n_before" -ge 1 ]; then
            if [ "$alive" -eq 0 ]; then
                pass "no descendant of the forking resident survived ($n_before processes, 0 alive)"
            else
                fail "$alive of $n_before descendants survived the stop"
            fi
        fi
        if [ -e "/sys/fs/cgroup$cg" ]; then
            fail "the resident's cgroup still exists after the stop: $cg"
        else
            pass "the resident's cgroup itself is gone"
        fi
    fi

    echo
    echo "== the second half of case 1: a resident that does start is genuinely confined"
    set_claude_bin "$FIXTURES/escaping-resident.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the confinement-canary resident did not start: $LAST_ERR"
    else
        eid="$LAST_OUT"
        STARTED_UNITS+=("resident-$eid.service")
        wait_for_session "$eid" >/dev/null || fail "the confinement-canary resident never reported a session id"
        # It writes its marker and exits on its own; give it a moment, then
        # stop it either way (a no-op "not-found" if it already has).
        sleep 1
        run_cp stop "$eid" || true

        # Asserted positively, from what the resident said about its own
        # attempt. Testing only for the marker's absence passes identically
        # when the resident never ran at all -- which it did, once, right
        # beside a failure reporting that this very resident never produced a
        # session id. An absent file is not evidence of confinement; a
        # resident reporting that its write was refused is.
        trace="$SCRATCH/traces/trace%2F$eid.jsonl"
        if [ ! -s "$trace" ]; then
            fail "the confinement-canary resident produced no trace, so nothing about its confinement was measured"
        elif grep -q '"escape":"denied"' "$trace"; then
            pass "a resident tried to write outside its ReadWritePaths and was refused (ProtectSystem=strict + ProtectHome=read-only held)"
        elif grep -q '"escape":"succeeded"' "$trace"; then
            fail "a resident wrote outside its ReadWritePaths — confinement did not hold"
        else
            fail "the confinement-canary resident never reported whether its write was refused"
        fi

        # Belt and braces: the resident's own account agreeing with what is on
        # the filesystem. A marker here means the write landed on the real
        # $HOME whatever the trace claims.
        if compgen -G "$HOME/.tunel-smoke-escape-canary-*" >/dev/null; then
            fail "a marker was written outside the resident's boundary"
            echo "       escaped marker retained for after-work review"
        fi
    fi

    echo
    echo "== 5. interrupt stops a resident and brings it back on the same session id"
    set_claude_bin "$FIXTURES/fake-claude.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the interrupt-case resident did not start: $LAST_ERR"
    else
        iid="$LAST_OUT"
        STARTED_UNITS+=("resident-$iid.service")
        before_sid="$(wait_for_session "$iid")" || fail "the resident never reported a session id to interrupt"
        run_cp stop "$iid" --interrupt
        if [ "$LAST_OUT" = "interrupted" ]; then
            pass "interrupt acked as interrupted (not stopped)"
        else
            fail "interrupt: result=$LAST_OUT"
        fi
        after_sid="$(wait_for_session "$iid")" || fail "the resident did not come back and report a session id after the interrupt"
        if [ -n "$before_sid" ] && [ "$before_sid" = "$after_sid" ]; then
            pass "the resident came back on the same session id ($after_sid)"
        else
            fail "session id changed across the interrupt: before=$before_sid after=$after_sid"
        fi
        state="$(registry_state "$iid")"
        if [ "$state" != "stopped" ]; then
            pass "the resident is not left down after an interrupt (state=$state)"
        else
            fail "the resident is stopped after an interrupt, which should have brought it back"
        fi
        # The session is coming back, so nothing about it ended. The daemon
        # saw the killed process's connection close a few milliseconds after
        # the CLI's kill and had to decide, in another process, what that death
        # meant; the only thing it can read is the record, which is why the
        # interrupt writes what it intends before it kills.
        if [ -n "$LINK_PID" ]; then
            sleep 0.5
            if notified "$iid"; then
                fail "an interrupt was pushed to the phone as the session ending"
            else
                pass "an interrupt announced nothing: the session is coming back, not ending"
            fi
        else
            skip "whether an interrupt announced anything: no python3 to stand in for tunneld on the link socket"
        fi
        run_cp stop "$iid"
        [ "$LAST_OUT" = "stopped" ] || fail "cleanup: could not stop the interrupt-case resident afterward (result=$LAST_OUT)"
    fi

    echo
    echo "== 5b. a handoff is not announced as the session ending"
    # The one case that cannot be tested inside a single process at all:
    # `handoff` is a one-shot `tunel-cp` invocation, and the daemon whose shim
    # thread sees the resident die is a different process with a different
    # copy of every lock. What keeps them in step is the record, which the
    # handoff writes before the kill rather than after it.
    set_claude_bin "$FIXTURES/idle-claude.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the handoff-case resident did not start: $LAST_ERR"
    else
        hid="$LAST_OUT"
        STARTED_UNITS+=("resident-$hid.service")
        hsid="$(wait_for_session "$hid")" || fail "the handoff-case resident never reported a session id"
        run_cp handoff "$hid"
        if [ "$LAST_RC" -eq 0 ] && printf '%s' "$LAST_OUT" | grep -qF "claude --resume $hsid"; then
            pass "handoff printed the resume line for the session ($hsid)"
        else
            fail "handoff: rc=$LAST_RC out=$LAST_OUT err=$LAST_ERR"
        fi
        sleep 0.5
        hstate="$(registry_state "$hid")"
        if [ "$hstate" = "handed-off" ]; then
            pass "the record says the session was handed off, not merely stopped"
        else
            fail "a handed-off session is recorded '$hstate'; the activity map cannot say why it is down, and a forget would remove the record holding the session id resume needs"
        fi
        if [ -n "$LINK_PID" ]; then
            if notified "$hid"; then
                fail "a handoff was pushed to the phone as the session ending"
            else
                pass "a handoff announced nothing: the session moved to a terminal, it did not end"
            fi
        else
            skip "whether a handoff announced anything: no python3 to stand in for tunneld on the link socket"
        fi
    fi

    echo
    echo "== 6. a resident that dies without being asked is recorded stopped, and the phone is told"
    # `tunel-cp stop` cannot show this: that command writes the record itself,
    # so the registry reads `stopped` afterwards whether or not the daemon
    # noticed anything. What the daemon has to survive is the resident going
    # away without it — which is also exactly what its own stop looks like
    # from the connection's side, since the kill is a SIGKILL to everything in
    # the cgroup and the resident never gets to report an exit. Recorded and
    # announced from the connection closing, or a stopped session is silent
    # and a crashed one sits on the map as `running` forever: a row the phone
    # offers to chat with, which `forget` then refuses to remove.
    set_claude_bin "$FIXTURES/idle-claude.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the out-of-band-kill resident did not start: $LAST_ERR"
    else
        kid="$LAST_OUT"
        STARTED_UNITS+=("resident-$kid.service")
        wait_for_session "$kid" >/dev/null || fail "the out-of-band-kill resident never reported a session id"
        # The kill the control plane is not the author of, and the same
        # sequence its own stop delivers: freeze, kill, thaw (see `stop_plan`).
        # The freeze is not decoration here either — signalling a live cgroup
        # races its processes' own teardown, and `systemctl kill` reports
        # `Invalid argument` for an auxiliary process that exits between being
        # listed and being signalled. None of the three exit codes is the claim
        # this case makes, so none of them ends the run; what is asserted is
        # what the control plane did about it.
        systemctl --user freeze "resident-$kid.service" >/dev/null 2>&1 || true
        kill_msg="$(systemctl --user kill --signal=SIGKILL --kill-whom=all "resident-$kid.service" 2>&1)" || true
        systemctl --user thaw "resident-$kid.service" >/dev/null 2>&1 || true
        for _ in $(seq 1 100); do
            [ "$(registry_state "$kid")" = "stopped" ] && break
            sleep 0.1
        done
        kstate="$(registry_state "$kid")"
        if [ "$kstate" = "stopped" ]; then
            pass "a resident killed without warning is recorded stopped"
        else
            fail "a resident killed without warning is still recorded '$kstate'; the phone would offer to chat with a process that is gone, and a forget would refuse to remove it"
            [ -z "$kill_msg" ] || echo "       the kill said: $kill_msg"
        fi
        control="$SCRATCH/traces/control.jsonl"
        if [ -s "$control" ] && grep -F "resident_exited" "$control" | grep -qF "$kid"; then
            pass "its end was published to the control channel"
        else
            fail "nothing on the control channel says the resident ended"
        fi
        if [ -n "$LINK_PID" ]; then
            if wait_for_notify "$kid"; then
                pass "a push notification for that session reached the tunnel"
            else
                fail "no push notification for the session reached the tunnel — a device that belled it would hear nothing"
            fi
        else
            skip "the push notification itself: no python3 to stand in for tunneld on the link socket"
        fi
    fi

    echo
    echo "== 7. the operator's opening words never reach another resident's view"
    # `/proc/<pid>/cmdline` is readable by everything running as this user, and
    # on this machine that is every other resident. So the first message a
    # session is given travels as a systemd credential: a tmpfs the manager
    # builds for this unit alone, mode 0400, populated before execve.
    #
    # This is the only place that can check it. `make check` boots a fake
    # harness under a plain-child launcher with no manager at all, so nothing
    # in it can see a credential either arrive or fail to.
    secret="opening-words-$RANDOM$RANDOM"
    printf '%s\n' "$secret" > "$PROJ/mandate.md"
    set_claude_bin "$FIXTURES/idle-claude.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the credential-case resident did not start: $LAST_ERR"
    else
        pid_case="$LAST_OUT"
        STARTED_UNITS+=("resident-$pid_case.service")
        wait_for_session "$pid_case" >/dev/null || fail "the credential-case resident never reported a session id"

        mainpid="$(systemctl --user show -p MainPID --value "resident-$pid_case.service" 2>/dev/null || true)"
        if [ -z "$mainpid" ] || [ "$mainpid" = "0" ]; then
            fail "could not find the resident's MainPID, so nothing about its command line was measured"
        elif ! [ -r "/proc/$mainpid/cmdline" ]; then
            fail "/proc/$mainpid/cmdline is unreadable, so nothing about its command line was measured"
        else
            # NUL-delimited; `tr` makes it greppable without changing what is
            # there. Asserted positively as well: the model id *is* on the
            # command line, so a pass here cannot come from reading an empty
            # file or the wrong process.
            cmdline="$(tr '\0' ' ' < "/proc/$mainpid/cmdline")"
            if printf '%s' "$cmdline" | grep -qF "$pid_case"; then
                if printf '%s' "$cmdline" | grep -qF "$secret"; then
                    fail "the operator's opening words are in /proc/$mainpid/cmdline, readable by every other resident"
                else
                    pass "the opening words are not on the resident's command line"
                fi
            else
                fail "/proc/$mainpid/cmdline does not name this resident, so the check read the wrong process"
            fi
        fi

        # The credential itself: systemd reports the property but never its
        # contents, which is the point.
        loadcred="$(systemctl --user show -p LoadCredential --value "resident-$pid_case.service" 2>/dev/null || true)"
        if [ -z "$loadcred" ]; then
            fail "the unit loaded no credential, so the resident was given its prompt some other way"
        elif printf '%s' "$loadcred" | grep -qF "$secret"; then
            fail "the opening words are visible in the unit's LoadCredential property"
        else
            pass "the unit loads a prompt credential and does not expose its contents ($loadcred)"
        fi

        # And the staging file the launcher wrote is gone once the launch
        # returned -- it exists only for the instant systemd needs to read it.
        if compgen -G "$SCRATCH/traces/.prompt-resident-$pid_case.service" >/dev/null; then
            fail "the staged prompt file outlived the launch"
        else
            pass "the staged prompt file was cleared after the launch"
        fi

        run_cp stop "$pid_case" || true
    fi
    echo "do the thing" > "$PROJ/mandate.md"

    echo
    echo "== 8. a resident is held to the machine's ceilings, and says so when one of them stops it"
    # The only place this can be checked. `make check` boots the walkthrough
    # with `--no-systemd`, which launches a resident as a plain child with no
    # unit and therefore no cgroup properties at all — so nothing in it can see
    # a ceiling either applied or hit.
    #
    # Two halves. The first is that the ceilings really are on the unit, read
    # back from the manager rather than from the argv the launcher built. The
    # second is the sentence the operator gets when one of them is what stopped
    # the resident, which is written by the control plane because the shim is
    # inside the cgroup that was emptied and cannot report its own death.
    #
    # Only a wall, deliberately. An earlier version of this case also wrote a
    # `memory_high` below it, and that is what took the session running the
    # test down — twice, on 6 September: the throttle stalled the fixture in
    # reclaim at 58 MiB without ever killing it, the stall read as pressure on
    # the whole login slice, and `systemd-oomd` killed the largest sibling.
    # `ResidentLimits` in the launcher carries the measurement.
    printf 'memory_max = "64M"\n' >> "$CFG"
    set_claude_bin "$FIXTURES/greedy-resident.sh"
    run_cp start --dir "$PROJ" --mandate "$PROJ/mandate.md"
    if [ "$LAST_RC" -ne 0 ]; then
        fail "the ceiling-case resident did not start: $LAST_ERR"
    else
        gid="$LAST_OUT"
        gunit="resident-$gid.service"
        STARTED_UNITS+=("$gunit")
        props="$(systemctl --user show "$gunit" \
            -p MemoryMax -p MemorySwapMax -p TasksMax -p CPUWeight -p OOMScoreAdjust -p OOMPolicy 2>&1)"
        check "the unit is walled at the configured MemoryMax" "$props" "MemoryMax=67108864"
        # Shipped by the launcher, not set here: `MemoryMax` is not a wall on
        # a host with swap. The kernel answers the ceiling by paging the cgroup
        # out, and the kill happens only when swap is exhausted too — which on
        # this machine would mean filling the swapfile on the fixture's behalf.
        check "the unit is denied swap, so the wall is a wall" "$props" "MemorySwapMax=0"
        check "the unit carries the default task ceiling" "$props" "TasksMax=4096"
        check "the unit runs at the resident processor share" "$props" "CPUWeight=50"
        # The inversion that protects the kill switch: the resident is the
        # kernel's preferred victim, and `tunel-cp` is not.
        check "the resident is the preferred OOM victim" "$props" "OOMScoreAdjust=1000"
        # Untouched on purpose. Under `stop` a greedy *child* — which is what a
        # harness is — takes the whole unit down and systemd reports `oom-kill`
        # for it; under `continue` the unit lives on and the kill is invisible.
        check "the unit keeps the OOM policy that makes a child's kill legible" "$props" "OOMPolicy=stop"

        wait_for_session "$gid" >/dev/null || fail "the ceiling-case resident never reported a session id"
        # The control plane is taken away before the resident dies, and that is
        # the case being reproduced rather than a convenience: a resident is a
        # unit in the operator's own manager and outlives a `tunel-cp` restart,
        # so a deploy — or a crash — leaves exactly this, a record saying
        # `running` and a unit that died while nothing was watching. It is the
        # sweep, on the next control plane's first pass, that has to say what
        # happened to it.
        kill -9 "$SERVE_PID" >/dev/null 2>&1 || true
        wait "$SERVE_PID" 2>/dev/null || true
        SERVE_PID=""

        gone=0
        for _ in $(seq 1 120); do
            state="$(systemctl --user show "$gunit" -p LoadState --value 2>/dev/null || true)"
            [ "$state" = "not-found" ] && { gone=1; break; }
            sleep 0.5
        done
        if [ "$gone" -eq 1 ]; then
            # Only that the unit ended — not yet why. The fixture bounds its
            # own address space, so it dies on its own if the ceiling was never
            # applied, and that ending looks identical here. The two checks
            # below are the ones that tell a cgroup kill from a fixture giving
            # up: systemd's own verdict in the journal, and the sentence the
            # control plane writes on the row.
            pass "the ceiling-case resident's unit ended"
        else
            fail "the resident outlived its memory ceiling (LoadState=$state); nothing below is about a ceiling kill"
        fi
        # The journal line the control plane reads, asserted for itself: it is
        # systemd's verdict on the *unit*, and it is a different claim from the
        # `killed by the OOM killer` line beside it, which is written even when
        # the unit went on running.
        jrnl="$(journalctl --user -u "$gunit" --no-pager -o cat -n 50 2>/dev/null || true)"
        check "systemd recorded the unit's own oom-kill verdict" "$jrnl" "Failed with result 'oom-kill'."

        # Past the settle deadline, so the record is one a sweep examines
        # rather than one it steps over for being too freshly written to have
        # concluded anything about.
        sleep 11
        "$CP" --config "$CFG" serve >"$SCRATCH/serve2.log" 2>&1 &
        SERVE_PID=$!
        for _ in $(seq 1 50); do
            [ -S "$SCRATCH/adapter.sock" ] && break
            sleep 0.1
        done
        for _ in $(seq 1 100); do
            [ "$(registry_state "$gid")" = "stopped" ] && break
            sleep 0.1
        done
        gstate="$(registry_state "$gid")"
        greason="$(jq -r --arg id "$gid" '.[$id].reason // ""' "$SCRATCH/registry.json" 2>/dev/null)"
        if [ "$gstate" = "stopped" ]; then
            pass "a resident stopped at a ceiling is recorded stopped"
        else
            fail "a resident stopped at a ceiling is recorded '$gstate'"
        fi
        if [ "$greason" = "stopped at a memory limit" ]; then
            pass "and the row says what stopped it: $greason"
        else
            fail "the row says '$greason', not what stopped the resident"
        fi
    fi
fi

echo
if [ "$FAILURES" -eq 0 ]; then
    echo "PASS — $CHECKS checks, 0 failures"
else
    echo "FAIL — $CHECKS checks, $FAILURES failures"
fi
exit "$((FAILURES > 0))"

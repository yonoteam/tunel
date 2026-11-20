#!/usr/bin/env bash
# preflight.sh — what the selected gates need, checked in seconds.
#
# Usage:
#   scripts/preflight.sh <gate>...      the prerequisites of these gates
#   scripts/preflight.sh --leftovers    test stacks an interrupted run left
#
# A gate's prerequisites are checked before the gate run starts, so a missing
# tool fails in seconds instead of after the gates before it. Each failed check
# prints one line,
#   preflight: <gates>: <what is missing> — <the command that fixes it>
# naming the selected gates that need it, and the exit status is 3. A gate
# with no prerequisites, or a name this script does not know, checks nothing.
# It reads the environment scripts/run.sh set (CARGO_HOME, npm_config_cache)
# and changes none of it.
#
# --leftovers runs while the test lock is held, when no stack of this
# repository can legitimately be running. The walkthrough and device stacks
# live under the common repository's tmp/ (walkthrough-<hash>, device-<hash>)
# whichever worktree started them, so a process whose command line names
# either is a stack an interrupted run left behind. Each is named, with the
# command that stops it, and the exit status is 3. Nothing is killed.
set -uo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

if [[ ${1:-} == --leftovers ]]; then
    common_dir=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir) || exit 2
    common_root=$(dirname "$common_dir")
    found=()
    for proc in /proc/[0-9]*; do
        pid=${proc#/proc/}
        [[ $pid != "$$" && $pid != "$BASHPID" ]] || continue
        # 2>/dev/null first: a process that exits mid-scan fails the input
        # redirection, which is reported before a later 2>/dev/null applies.
        cmdline=$(tr '\0' ' ' 2>/dev/null <"$proc/cmdline") || continue
        cmdline=${cmdline% }
        case $cmdline in
            *"$common_root/tmp/walkthrough-"* | *"$common_root/tmp/device-"*)
                found+=("$pid")
                printf 'preflight: leftover: %s %s\n' "$pid" "$cmdline" >&2 ;;
        esac
    done
    if [[ ${#found[@]} -gt 0 ]]; then
        printf 'stop them with: kill %s\n' "${found[*]}" >&2
        exit 3
    fi
    exit 0
fi

declare -A want=()
for gate in "$@"; do want[$gate]=1; done

# The selected gates among $@, joined with commas; empty when none is.
needing() {
    local gate out=()
    for gate in "$@"; do
        [[ -n ${want[$gate]:-} ]] && out+=("$gate")
    done
    local IFS=,
    printf '%s' "${out[*]}"
}

failed=0
report() {
    printf 'preflight: %s: %s — %s\n' "$1" "$2" "$3" >&2
    failed=1
}

# Missing counts as writable when the directory it would be made in is.
writable() {
    if [[ -e $1 ]]; then
        [[ -w $1 ]]
    else
        [[ -w $(dirname "$1") ]]
    fi
}

# cargo and npm fall back to the account's home directory when HOME is
# unset, and so does this.
home=${HOME:-$(getent passwd "$(id -u)" | cut -d: -f6)}

gates=$(needing cargo-test)
if [[ -n $gates ]] && ! cargo nextest --version >/dev/null 2>&1; then
    report "$gates" 'cargo nextest does not run' 'cargo install --locked cargo-nextest'
fi

gates=$(needing cargo-test)
if [[ -n $gates ]] && ! command -v minisign >/dev/null 2>&1; then
    report "$gates" 'minisign is not on PATH' 'sudo apt-get install minisign'
fi

gates=$(needing cargo-test)
if [[ -n $gates ]]; then
    for tool in socat python3; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            report "$gates" "$tool is not on PATH" "sudo apt-get install $tool"
        fi
    done
fi

gates=$(needing cargo-audit)
if [[ -n $gates ]] && ! cargo audit --version >/dev/null 2>&1; then
    # The pinned install CI runs, read from its workflow so the two cannot
    # drift.
    install=$(sed -n 's/^ *- run: \(cargo install cargo-audit .*\)$/\1/p' \
        "$root/.github/workflows/quality.yml" 2>/dev/null | head -n 1)
    report "$gates" 'cargo audit does not run' "${install:-cargo install cargo-audit --locked}"
fi

gates=$(needing cargo-fmt cargo-clippy cargo-clippy-default stack-build cargo-test cargo-audit)
cargo_home=${CARGO_HOME:-$home/.cargo}
if [[ -n $gates ]] && ! writable "$cargo_home"; then
    report "$gates" "$cargo_home is not writable" 'run through scripts/run.sh, or export CARGO_HOME=<a writable directory>'
fi

gates=$(needing pwa-typecheck pwa-unit pwa-walkthrough pwa-build pwa-targets pwa-device npm-audit)
npm_cache=${npm_config_cache:-$home/.npm}
if [[ -n $gates ]] && ! writable "$npm_cache"; then
    report "$gates" "$npm_cache is not writable" 'run through scripts/run.sh, or export npm_config_cache=<a writable directory>'
fi

gates=$(needing pwa-unit pwa-walkthrough pwa-device pwa-targets)
if [[ -n $gates ]]; then
    if [[ -L $root/pwa/node_modules || ! -d $root/pwa/node_modules ]]; then
        if [[ -L $root/pwa/node_modules ]]; then
            report "$gates" 'pwa/node_modules is a symlink, not this checkout'"'"'s own install' \
                'unlink pwa/node_modules && npm --prefix pwa ci'
        else
            report "$gates" 'pwa/node_modules is missing' 'npm --prefix pwa ci'
        fi
    elif ! (cd "$root/pwa" && node -e "for (const m of ['undici','vitest','playwright','jsdom']) require.resolve(m)") >/dev/null 2>&1; then
        report "$gates" 'a test module (undici, vitest, playwright or jsdom) does not resolve from pwa/' 'npm --prefix pwa ci'
    fi
fi

gates=$(needing pwa-device)
if [[ -n $gates ]] && ! (cd "$root/pwa" && node -e "require('fs').accessSync(require('playwright').webkit.executablePath())") >/dev/null 2>&1; then
    report "$gates" "Playwright's WebKit is not installed" '(cd pwa && npx playwright install webkit)'
fi

gates=$(needing pwa-targets)
if [[ -n $gates ]] && ! (cd "$root" && node pwa/scripts/check-targets.mjs --print-browser) >/dev/null 2>&1; then
    report "$gates" 'no headless Chromium for the target check' \
        '(cd pwa && npx playwright install chromium-headless-shell), or export CHROME_PATH=<a Chromium binary>'
fi

gates=$(needing asr-unit)
if [[ -n $gates ]] && ! XDG_CACHE_HOME="$root/tmp/mamba-cache" micromamba run -n tunel python -c '' >/dev/null 2>&1; then
    # The pinned versions scripts/install-asr.sh creates the environment with,
    # read from it so the two cannot drift; it refuses any other Python.
    create=$(sed -n 's/^ *"\$micromamba_bin" \(create -y -n tunel .*\)$/micromamba \1/p' \
        "$root/scripts/install-asr.sh" 2>/dev/null | head -n 1)
    report "$gates" "the micromamba environment tunel does not run python" \
        "${create:-scripts/install-asr.sh, which creates it with the versions it pins}"
fi

((failed)) && exit 3
exit 0

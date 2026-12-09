#!/usr/bin/env bash
#
# check.sh --everything        every gate, required before a merge to main
#                              and before staging a deploy
# check.sh --affected [BASE]   only the gates the changed files can affect
#                              (BASE defaults to the merge base with main),
#                              stops at the first stage with a failure
# check.sh --list-selected --everything | --affected [BASE] | --paths
#                              the gates a run would select, one per line,
#                              without running them. --paths reads the changed
#                              paths from stdin
#
# The file named by `TUNEL_RUN_MANIFEST` (set by `scripts/run.sh`) contains
# `selected: <gates>` before the first gate, then only each PASS, FAIL and
# NOT-RUN result as it becomes available.

set -uo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

cargo_target_dir=${CARGO_TARGET_DIR:-target}
TUNEL_CARGO_DEBUG_DIR=$(realpath -m -- "$cargo_target_dir")/debug
export TUNEL_CARGO_DEBUG_DIR

# The advisory database defaults to `$CARGO_HOME`, which is read-only under
# a resident's `ProtectHome=read-only`. Redirect it only when that directory
# is not writable so the audit can run. Otherwise retain the shared cache.
cargo_audit_db_env() {
    local home="${CARGO_HOME:-$HOME/.cargo}"
    if [ -w "$home" ]; then
        "$@"
    else
        local db="$PWD/tmp/advisory-db"
        mkdir -p "$db"
        printf '%s is not writable; advisory database goes to %s\n' "$home" "$db" >&2
        CARGO_AUDIT_DB="$db" "$@"
    fi
}
# Gates run through `bash -c`, which inherits only exported shell functions.
export -f cargo_audit_db_env

# Require nextest: falling back to `cargo test` would let sibling tests share
# a process and cause intermittent failures.
cargo_test='cargo nextest --version >/dev/null 2>&1 || { echo "cargo-nextest is required: cargo install cargo-nextest --locked" >&2; exit 1; }; cargo nextest run --workspace --show-progress=none && cargo test --doc --workspace'

# Run cheap static checks first to report their failures in seconds.
# The `stack-build` gate rebuilds daemons before PWA tests start them. The
# walkthrough and the pairing integration test in `pwa-unit` check only that
# the binaries exist, so a PWA-only run could otherwise test stale daemons.
gates=(
    cargo-fmt            'cargo fmt --check'
    cargo-clippy         'cargo clippy --workspace --all-targets -- -D warnings'
    cargo-clippy-default 'cargo clippy --workspace -- -D warnings'
    pwa-typecheck        'npm --prefix pwa run typecheck'
    model-purity         'node scripts/check-model-purity.mjs'
    registry-closures    'node scripts/check-registry-closures.mjs'
    test-waits           'node scripts/check-test-waits.mjs'
    unit-claims          'node scripts/check-units.mjs'
    test-check           'bash scripts/test-check.sh'
    stack-build          'cargo test --workspace --no-run'
    pwa-build            'npm --prefix pwa run build'
    cargo-test           "$cargo_test"
    asr-unit             'make --no-print-directory asr-unit'
    pwa-unit             'npm --prefix pwa run test:unit'
    pwa-walkthrough      'TUNEL_REQUIRE_WALKTHROUGH=1 npm --prefix pwa run test:walkthrough'
    pwa-targets          'npm --prefix pwa run check:targets'
    pwa-device           'TUNEL_REQUIRE_DEVICE=1 npm --prefix pwa run test:device'
    npm-audit            'npm --prefix pwa audit --audit-level=low'
    cargo-audit          'cargo_audit_db_env node scripts/check-rust-advisories.mjs'
)

# Execution follows `gates` order, not this table's order.
declare -A stages=(
    [cargo-fmt]=static [cargo-clippy]=static [cargo-clippy-default]=static
    [pwa-typecheck]=static [model-purity]=static [registry-closures]=static
    [test-waits]=static [unit-claims]=static [test-check]=static
    [stack-build]=build [pwa-build]=build
    [cargo-test]=tests [asr-unit]=tests
    [pwa-unit]=app [pwa-walkthrough]=app
    [pwa-targets]=browser [pwa-device]=browser
    [npm-audit]=external [cargo-audit]=external
)
# A failed build prevents app and browser tests from testing stale daemons
# or an old bundle. Record those gates as NOT-RUN.
declare -A stage_needs=([app]=build [browser]=build)

declare -A selected=()
select_gates() { for g in "$@"; do selected[$g]=1; done; }
select_everything() {
    for ((i = 0; i < ${#gates[@]}; i += 2)); do selected[${gates[$i]}]=1; done
}

# PWA unit tests read the generated constants files and the proto vectors (never
# Rust source), and their pairing integration test starts daemons, so Rust
# changes select both PWA test gates.
# For Rust-only changes, leave the slowest, least deterministic device suite
# to the full gate and report its omission.
rust_row=(cargo-fmt cargo-clippy cargo-clippy-default cargo-test registry-closures pwa-unit pwa-walkthrough test-waits)
pwa_row=(pwa-typecheck pwa-unit pwa-walkthrough pwa-build pwa-targets pwa-device test-waits)

# Select only a test file's own gates unless other suites read or import it,
# avoiding stacks a test-only change cannot affect. For proto vectors, the
# tunel-cp constants and phone sentences files, shared
# support, the device screen imported by the walkthrough and the fake harness
# started by the pairing test, return 1 so `select_for_path` applies its general
# rules, including `rust_row` and `pwa_row` selections. Also return 1 for tests
# under a crate's `src/` because they compile into the crate, even when their
# directory is named `tests`.
select_for_test_path() {
    case $1 in
        crates/*/src/*) return 1 ;;
        crates/proto/tests/* | crates/tunel-cp/tests/fixtures/fake-claude.sh) return 1 ;;
        crates/tunel-cp/tests/constants.json) return 1 ;;
        crates/tunel-cp/tests/phone-sentences.json) return 1 ;;
        crates/*/tests/*) select_gates cargo-fmt cargo-clippy cargo-test test-waits ;;
        pwa/test/device/*.test.ts) select_gates pwa-typecheck pwa-build pwa-device test-waits ;;
        pwa/test/walkthrough/fixtures/*) return 1 ;;
        pwa/test/walkthrough/*.test.ts) select_gates pwa-typecheck pwa-walkthrough test-waits ;;
        pwa/test/views/*.test.ts | pwa/test/model/*.test.ts | pwa/test/integration/*.test.ts) select_gates pwa-typecheck pwa-unit test-waits ;;
        pwa/test/*/*) return 1 ;;
        pwa/test/*.test.ts | pwa/test/*.test.mjs) select_gates pwa-typecheck pwa-unit test-waits ;;
        *) return 1 ;;
    esac
}

# Combine every matching rule (`;;&` continues matching).
select_for_path() {
    select_for_test_path "$1" && return
    local matched=0
    case $1 in
        crates/* | Cargo.toml | Cargo.lock | rust-toolchain* | .cargo/*) matched=1; select_gates "${rust_row[@]}" ;;&
        Cargo.lock) select_gates cargo-audit ;;&
        Cargo.toml) select_gates "${pwa_row[@]}" ;;&
        pwa/src/model/*) select_gates model-purity ;;&
        pwa/*) matched=1; select_gates "${pwa_row[@]}" ;;&
        pwa/package*.json) select_gates npm-audit test-check ;;&
        pwa/test/walkthrough/fixtures/*) select_gates cargo-test ;;&
        asr/*) matched=1; select_gates asr-unit ;;&
        deploy/* | install.sh) matched=1; select_gates unit-claims cargo-test ;;&
        scripts/lib/*) matched=1; select_gates unit-claims cargo-test ;;&
        deploy/tunel-asr.service) select_gates asr-unit ;;&
        scripts/check-registry-closures.mjs) matched=1; select_gates registry-closures ;;&
        scripts/check-model-purity.mjs) matched=1; select_gates model-purity ;;&
        scripts/check-units.mjs) matched=1; select_gates unit-claims ;;&
        scripts/check-test-waits.mjs) matched=1; select_gates test-waits test-check ;;&
        scripts/*advisor*.mjs) matched=1; select_gates cargo-audit pwa-unit ;;&
        scripts/tunel-stage.sh | scripts/build-bundle.sh | scripts/release-assets.sh | scripts/sign-release.sh | .config/nextest.toml) matched=1; select_gates cargo-test ;;&
        scripts/install-asr.sh | scripts/test-install-asr.sh) matched=1; select_gates asr-unit ;;&
        scripts/check.sh | scripts/test-check.sh | Makefile) matched=1; select_everything ;;&
        *.md | docs/*) matched=1 ;;
    esac
    ((matched)) || select_everything
}

# PWA tests that start daemons need `stack-build` unless `cargo-test` is
# selected to build the daemons.
select_for_paths() {
    local path
    while IFS= read -r path; do
        [[ -n $path ]] && select_for_path "$path"
    done
    if [[ -n ${selected[pwa-unit]:-}${selected[pwa-walkthrough]:-}${selected[pwa-device]:-} && -z ${selected[cargo-test]:-} ]]; then
        selected[stack-build]=1
    fi
}

usage() {
    printf 'make check-everything   every gate; before a merge to main and before a deploy\n' >&2
    printf 'make check-affected     only the gates the changed files can affect [BASE=<rev>]\n' >&2
    exit 2
}

list_only=0
if [[ ${1:-} == --list-selected ]]; then
    list_only=1
    shift
fi

mode=${1:-}
case $mode in
    --everything)
        select_everything
        ;;
    --affected)
        base=${2:-$(git merge-base main HEAD)} || exit 2
        # Include both names of a renamed path so gates selected by its old
        # name also run.
        changed=$({ git diff --no-renames --name-only "$base" -- && git ls-files --others --exclude-standard; } | sort -u) || exit 2
        if [[ -z $changed ]]; then
            printf 'nothing changed against %s; run make check-everything\n' "$base" >&2
            exit 1
        fi
        # Only gate names reach stdout in list mode.
        if ((list_only)); then
            printf 'changed against %s:\n%s\n' "$base" "$changed" >&2
        else
            printf 'changed against %s:\n%s\n' "$base" "$changed"
        fi
        select_for_paths <<<"$changed"
        ;;
    --paths)
        ((list_only)) || usage
        select_for_paths
        ;;
    *)
        usage
        ;;
esac

order=()
for ((i = 0; i < ${#gates[@]}; i += 2)); do
    [[ -n ${selected[${gates[$i]}]:-} ]] && order+=("${gates[$i]}")
done

if ((list_only)); then
    ((${#order[@]} == 0)) || printf '%s\n' "${order[@]}"
    exit 0
fi

live=${TUNEL_RUN_MANIFEST:-}
[[ -z $live ]] || printf 'selected: %s\n' "${order[*]}" >"$live"
record() {
    manifest+=("$1")
    [[ -z $live ]] || printf '%s\n' "$1" >>"$live"
}

# Under `--everything`, skip only stages that depend on a failed stage.
# Under `--affected`, finish the first failing stage and skip later stages
# to report failures sooner.
manifest=()
failed=0
first_failed_stage=''
declare -A stage_failed=()
for ((i = 0; i < ${#gates[@]}; i += 2)); do
    name=${gates[$i]} command=${gates[$i + 1]} stage=${stages[${gates[$i]}]}
    if [[ -z ${selected[$name]:-} ]]; then
        manifest+=("SKIP $name (no changed path selects it)")
        continue
    fi
    needs=${stage_needs[$stage]:-}
    if [[ $mode == --affected && -n $first_failed_stage && $first_failed_stage != "$stage" ]]; then
        record "NOT-RUN $name (stage $first_failed_stage failed)"
        failed=1
        continue
    fi
    if [[ -n $needs && -n ${stage_failed[$needs]:-} ]]; then
        record "NOT-RUN $name ($needs failed)"
        failed=1
        continue
    fi
    printf '\n==> %s: %s\n' "$name" "$command"
    started=$SECONDS
    if bash -c "$command"; then
        status=PASS
    else
        status=FAIL failed=1
        stage_failed[$stage]=1
        [[ -n $first_failed_stage ]] || first_failed_stage=$stage
    fi
    record "$status $name $((SECONDS - started))s"
done

printf '\nQUALITY GATE MANIFEST\n'
printf '%s\n' "${manifest[@]}"
if [[ -n ${selected[pwa-walkthrough]:-} && -z ${selected[pwa-device]:-} ]]; then
    printf '%s\n' 'pwa-device was not selected: the full gate runs WebKit before a merge.'
fi

if ((failed)); then
    printf 'QUALITY GATE FAILED\n'
    printf '%s\n' 'A wait expiring is a symptom, not the defect. Read the state and logs above.' \
        'Do not raise a limit or re-run until green; a failure that passes on re-run is diagnosed.'
    exit 1
fi

printf 'QUALITY GATE PASSED\n'

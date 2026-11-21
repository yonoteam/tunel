#!/usr/bin/env bash

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
test_root="$repo_root/tmp/check-gate-test"
fake_bin="$test_root/bin"
command_log="$test_root/commands.log"
real_node=$(command -v node)

# The three Vitest gates share this host with Rust and browser workloads. Keep
# their file-worker topology bounded in the package scripts themselves, so the
# same cap applies whether the gate or a developer invokes the named script.
"$real_node" - "$repo_root/pwa/package.json" <<'EOF'
const { readFileSync } = require('node:fs');
const pkg = JSON.parse(readFileSync(process.argv[2], 'utf8'));
for (const name of ['test:unit', 'test:walkthrough', 'test:device']) {
  const command = pkg.scripts?.[name] ?? '';
  if (!command.split(/\s+/).includes('--maxWorkers=50%')) {
    console.error(`${name} does not cap Vitest at --maxWorkers=50%: ${command}`);
    process.exitCode = 1;
  }
}
EOF

rm -rf "$test_root"
mkdir -p "$fake_bin"

# The fake cargo builds "fresh" daemons on any command that builds test
# binaries, so the PWA fake below can tell a run that booted stale ones.
cat >"$fake_bin/cargo" <<'EOF'
#!/usr/bin/env bash
set -eu
if [[ ${TUNEL_CHECK_FAIL:-} == cargo-audit ]]; then
    case "$1" in
        metadata) printf '{}'; exit 0 ;;
        audit) printf '{}'; exit 7 ;;
    esac
fi
printf 'cargo||%s\n' "$*" >>"$TUNEL_CHECK_COMMAND_LOG"
if [[ ${TUNEL_CHECK_FAIL:-} == stack-build && $* == 'test --workspace --no-run' ]]; then
    printf 'error: could not compile\n' >&2
    exit 101
fi
if [[ ${TUNEL_CHECK_FAIL:-} == no-nextest && $1 == nextest ]]; then
    printf 'error: no such command: `nextest`\n' >&2
    exit 101
fi
if [[ $1 == test || $* == 'nextest run'* ]]; then
    target_dir=$(realpath -m -- "${CARGO_TARGET_DIR:-target}")
    mkdir -p "$target_dir/debug"
    for binary in tunneld tunel-cp tunel-resident; do
        printf 'fresh\n' >"$target_dir/debug/$binary"
    done
fi
if [[ ${TUNEL_CHECK_FAIL:-} == cargo-clippy+pwa-walkthrough && $1 == clippy ]]; then
    exit 17
fi
EOF

cat >"$fake_bin/npm" <<'EOF'
#!/usr/bin/env bash
set -eu
printf 'npm|%s|%s\n' "${TUNEL_REQUIRE_WALKTHROUGH:-}" "$*" >>"$TUNEL_CHECK_COMMAND_LOG"
# Both PWA test gates boot the daemons: the walkthrough, and the pairing
# integration test among the unit tests.
if [[ $* == '--prefix pwa run test:unit' || $* == '--prefix pwa run test:walkthrough' ]]; then
    if [[ ${TUNEL_CARGO_DEBUG_DIR:-} != "$TUNEL_EXPECT_DEBUG_DIR" ]]; then
        printf 'PWA received debug dir %q, expected %q\n' \
            "${TUNEL_CARGO_DEBUG_DIR:-}" "$TUNEL_EXPECT_DEBUG_DIR" >&2
        exit 29
    fi
    for binary in tunneld tunel-cp tunel-resident; do
        [[ $(cat "$TUNEL_CARGO_DEBUG_DIR/$binary") == fresh ]]
        [[ $(cat "$TUNEL_STALE_DEBUG_DIR/$binary") == stale ]]
    done
fi
if [[ ${TUNEL_CHECK_FAIL:-} == cargo-clippy+pwa-walkthrough && $* == '--prefix pwa run test:walkthrough' ]]; then
    exit 23
fi
EOF

cat >"$fake_bin/micromamba" <<'EOF'
#!/usr/bin/env bash
set -eu
printf 'micromamba||%s\n' "$*" >>"$TUNEL_CHECK_COMMAND_LOG"
EOF

# The adapter substitution is scoped to the advisories script by name: a
# stand-in that execs it for every `node` gate would fail them all whenever
# the cargo-audit scenario is selected.
cat >"$fake_bin/node" <<'EOF'
#!/usr/bin/env bash
set -eu
printf 'node||%s\n' "$*" >>"$TUNEL_CHECK_COMMAND_LOG"
if [[ ${TUNEL_CHECK_FAIL:-} == cargo-audit && $* == *check-rust-advisories.mjs* ]]; then
    exec "$TUNEL_REAL_NODE" "$TUNEL_REAL_ADAPTER"
fi
EOF

chmod +x "$fake_bin/cargo" "$fake_bin/npm" "$fake_bin/node" "$fake_bin/micromamba"

# A fixture repository on `main` holding the gate, the runner the Makefile
# calls, the Makefile and a stub test-check, with stale daemons where a
# careless gate would find them.
make_repo() {
    local repo=$1
    mkdir -p "$repo/scripts" "$repo/target/debug"
    for script in check.sh run.sh capped.sh preflight.sh; do
        cp "$repo_root/scripts/$script" "$repo/scripts/$script"
    done
    cp "$repo_root/Makefile" "$repo/Makefile"
    printf '#!/usr/bin/env bash\nprintf "test-check||\\n" >>"$TUNEL_CHECK_COMMAND_LOG"\n' >"$repo/scripts/test-check.sh"
    printf '#!/usr/bin/env bash\nprintf "test-install-asr||\\n" >>"$TUNEL_CHECK_COMMAND_LOG"\n' >"$repo/scripts/test-install-asr.sh"
    printf 'target/\ncustom-target/\ntmp/\n' >"$repo/.gitignore"
    for binary in tunneld tunel-cp tunel-resident; do
        printf 'stale\n' >"$repo/target/debug/$binary"
    done
    git -C "$repo" init -q -b main
    git -C "$repo" add -A
    git -C "$repo" -c user.name=t -c user.email=t@t commit -qm fixture
}

# Every fixture gate runs outside any enclosing scripts/run.sh: this script is
# itself a gate, and a fixture writing to the enclosing run's manifest would
# record its gates as the real run's. $gate_manifest, when set, is the one
# manifest a fixture gate is given. Output and errors go to one file, except
# for --list-selected, whose stdout is the gate names alone: its errors go to
# <output>.err.
gate_manifest=''
run_gate() {
    local repo=$1 output=$2 failure=$3 errors=$2
    shift 3
    [[ $1 != --list-selected ]] || errors=$output.err
    : >"$command_log"
    (
        [[ $errors == "$output" ]] || exec 2>"$errors"
        cd "$repo"
        env -u TUNEL_RUN_MANIFEST -u TUNEL_RUN_HOLDER \
            ${gate_manifest:+TUNEL_RUN_MANIFEST="$gate_manifest"} \
            PATH="$fake_bin:$PATH" \
            CARGO_TARGET_DIR=custom-target \
            TUNEL_CHECK_COMMAND_LOG="$command_log" \
            TUNEL_CHECK_FAIL="$failure" \
            TUNEL_EXPECT_DEBUG_DIR="$repo/custom-target/debug" \
            TUNEL_STALE_DEBUG_DIR="$repo/target/debug" \
            TUNEL_REAL_NODE="$real_node" \
            TUNEL_REAL_ADAPTER="$repo_root/scripts/check-rust-advisories.mjs" \
            bash "$repo/scripts/check.sh" "$@"
    ) >"$output" 2>&1
}

# The manifest with each gate's wall time removed, after checking it is there.
manifest_from() {
    local manifest
    manifest=$(sed -n '/^QUALITY GATE MANIFEST$/,/^QUALITY GATE \(PASSED\|FAILED\)$/p' "$1")
    if grep -E '^(PASS|FAIL) ' <<<"$manifest" | grep -vqE '^(PASS|FAIL) [a-z-]+ [0-9]+s$'; then
        printf 'a ran gate has no wall time:\n%s\n' "$manifest" >&2
        exit 1
    fi
    sed -E 's/^((PASS|FAIL) [a-z-]+) [0-9]+s$/\1/' <<<"$manifest"
}

assert_equal() {
    local label=$1 expected=$2 actual=$3
    if [[ $actual != "$expected" ]]; then
        printf '%s mismatch\nexpected:\n%s\nactual:\n%s\n' "$label" "$expected" "$actual" >&2
        exit 1
    fi
}

assert_contains() {
    local label=$1 needle=$2 file=$3
    if ! grep -Fq -- "$needle" "$file"; then
        printf '%s: %q missing from:\n' "$label" "$needle" >&2
        cat "$file" >&2
        exit 1
    fi
}

# In run order: static, build, tests, app, browser, external.
all_gates='cargo-fmt cargo-clippy cargo-clippy-default pwa-typecheck model-purity registry-closures test-waits unit-claims test-check stack-build pwa-build cargo-test asr-unit pwa-unit pwa-walkthrough pwa-targets pwa-device npm-audit cargo-audit'

# The manifest for --everything, where each gate in $failing reads FAIL and
# each in $not_run reads NOT-RUN for $3.
everything_manifest() {
    local failing=" $1 " not_run=" ${2:-} " reason=${3:-} status=PASS
    printf 'QUALITY GATE MANIFEST\n'
    for gate in $all_gates; do
        if [[ $failing == *" $gate "* ]]; then printf 'FAIL %s\n' "$gate"; status=FAIL
        elif [[ $not_run == *" $gate "* ]]; then printf 'NOT-RUN %s (%s)\n' "$gate" "$reason"; status=FAIL
        else printf 'PASS %s\n' "$gate"; fi
    done
    [[ $status == PASS ]] && printf 'QUALITY GATE PASSED\n' || printf 'QUALITY GATE FAILED\n'
}

repo="$test_root/everything"
make_repo "$repo"

# Every gate, in order, as the fakes see it. The middle field is
# TUNEL_REQUIRE_WALKTHROUGH, which only pwa-walkthrough sets.
expected_commands=$(cat <<'EOF'
cargo||fmt --check
cargo||clippy --workspace --all-targets -- -D warnings
cargo||clippy --workspace -- -D warnings
npm||--prefix pwa run typecheck
node||scripts/check-model-purity.mjs
node||scripts/check-registry-closures.mjs
node||scripts/check-test-waits.mjs
node||scripts/check-units.mjs
test-check||
cargo||test --workspace --no-run
npm||--prefix pwa run build
cargo||nextest --version
cargo||nextest run --workspace --show-progress=none
cargo||test --doc --workspace
micromamba||run -n tunel python -m unittest discover -s asr/tests -t asr -v
test-install-asr||
npm||--prefix pwa run test:unit
npm|1|--prefix pwa run test:walkthrough
npm||--prefix pwa run check:targets
npm||--prefix pwa run test:device
npm||--prefix pwa audit --audit-level=low
node||scripts/check-rust-advisories.mjs
EOF
)

# Every ordinary fixture gate below runs with an enclosing manifest exported;
# none of them may write to it.
outer_manifest_set=${TUNEL_RUN_MANIFEST+set} outer_manifest=${TUNEL_RUN_MANIFEST-}
export TUNEL_RUN_MANIFEST="$test_root/enclosing-manifest"
printf 'sentinel\n' >"$TUNEL_RUN_MANIFEST"

out="$test_root/success.out"
run_gate "$repo" "$out" '' --everything || { cat "$out" >&2; exit 1; }
assert_equal "everything command log" "$expected_commands" "$(cat "$command_log")"
assert_equal "everything manifest" "$(everything_manifest '')" "$(manifest_from "$out")"

# The fake cargo fails on `$1 == clippy`, which takes both clippy gates down.
# A static failure stops nothing in an everything run.
out="$test_root/failure.out"
if run_gate "$repo" "$out" cargo-clippy+pwa-walkthrough --everything; then
    printf 'failing gate unexpectedly succeeded\n' >&2
    exit 1
fi
assert_equal "failure command log" "$expected_commands" "$(cat "$command_log")"
assert_equal "failure manifest" "$(everything_manifest 'cargo-clippy cargo-clippy-default pwa-walkthrough')" "$(manifest_from "$out")"
assert_contains "failure note" 'A wait expiring is a symptom, not the defect.' "$out"
if grep -Fq 'A wait expiring' "$test_root/success.out"; then
    printf 'a passing run printed the failure note\n' >&2
    exit 1
fi

out="$test_root/adapter-failure.out"
if run_gate "$repo" "$out" cargo-audit --everything; then
    printf 'adapter-failure gate unexpectedly succeeded\n' >&2
    exit 1
fi
assert_equal "adapter-failure manifest" "$(everything_manifest cargo-audit)" "$(manifest_from "$out")"
assert_contains "adapter-failure diagnostic" 'cargo audit exited 7, not the expected 0' "$out"

out="$test_root/no-nextest.out"
if run_gate "$repo" "$out" no-nextest --everything; then
    printf 'a run without nextest unexpectedly succeeded\n' >&2
    exit 1
fi
assert_equal "no-nextest manifest" "$(everything_manifest cargo-test)" "$(manifest_from "$out")"
assert_contains "no-nextest install line" 'cargo install cargo-nextest --locked' "$out"

# A build failure stops what depends on the build, and only that.
out="$test_root/build-failure.out"
if run_gate "$repo" "$out" stack-build --everything; then
    printf 'a failed build unexpectedly passed\n' >&2
    exit 1
fi
assert_equal "build-failure manifest" \
    "$(everything_manifest stack-build 'pwa-unit pwa-walkthrough pwa-targets pwa-device' 'build failed')" \
    "$(manifest_from "$out")"
if grep -Fq 'test:unit' "$command_log"; then
    printf 'a gate that depends on the build ran after it failed:\n' >&2
    cat "$command_log" >&2
    exit 1
fi

# The live manifest: the selection first, then each decided gate as it is
# decided, exactly as the printed manifest has them.
live="$test_root/live-manifest"
out="$test_root/live.out"
gate_manifest=$live
if run_gate "$repo" "$out" stack-build --everything; then
    printf 'a failed build unexpectedly passed\n' >&2
    exit 1
fi
gate_manifest=''
assert_equal "live manifest selection" "selected: $all_gates" "$(head -n 1 "$live")"
assert_equal "live manifest gates" \
    "$(sed -n '/^QUALITY GATE MANIFEST$/,/^QUALITY GATE FAILED$/p' "$out" | grep -E '^(PASS|FAIL|NOT-RUN) ')" \
    "$(tail -n +2 "$live")"

# Bare `make check` names both targets and fails, through the runner.
out="$test_root/bare.out"
if (cd "$repo" && env -u TUNEL_RUN_MANIFEST -u TUNEL_RUN_HOLDER make --no-print-directory check) >"$out" 2>&1; then
    printf 'bare make check unexpectedly succeeded\n' >&2
    exit 1
fi
assert_contains "bare check" 'make check-everything' "$out"
assert_contains "bare check" 'make check-affected' "$out"

# The Rust-and-PWA-unit shortcut is gone: the loop is check-affected.
if (cd "$repo" && make -n --no-print-directory check-fast) >"$test_root/check-fast.out" 2>&1; then
    printf 'make check-fast still exists\n' >&2
    exit 1
fi

# An empty change set is a refusal, not a pass.
out="$test_root/empty.out"
if run_gate "$repo" "$out" '' --affected; then
    printf 'an empty change set unexpectedly passed\n' >&2
    exit 1
fi
assert_contains "empty change set" 'nothing changed against' "$out"

# --affected: each changed path against the gates it must select (sorted).
# The Rust row leaves the device suite to the full gate.
rust='cargo-clippy cargo-clippy-default cargo-fmt cargo-test pwa-unit pwa-walkthrough registry-closures test-waits'
pwa='pwa-build pwa-device pwa-targets pwa-typecheck pwa-unit pwa-walkthrough test-waits'
all=$(tr ' ' '\n' <<<"$all_gates" | sort | xargs)
cases=(
    'crates/proto/src/frame.rs'               "$rust"
    'crates/tunneld/src/session.rs'           "$rust"
    'crates/proto/src/payload.rs pwa/src/frame-body.ts' "$rust $pwa"
    'crates/tunel-cp/src/testing.rs'          "$rust"
    'pwa/vitest.config.ts'                    "$pwa stack-build"
    'pwa/build.mjs'                           "$pwa stack-build"
    'git-rm:crates/proto/src/x.rs'            "$rust"
    'git-mv:crates/proto/src/y.rs:pwa/src/y.ts' "$rust $pwa"
    'some/unknown/path.txt'                   "$all"
    'Cargo.toml'                              "$rust $pwa"
    'Cargo.lock'                              "$rust cargo-audit"
    'rust-toolchain.toml'                     "$rust"
    '.cargo/config.toml'                      "$rust"
    'pwa/src/model/row.ts'                    "$pwa model-purity stack-build"
    'pwa/src/app.ts'                          "$pwa stack-build"
    'pwa/package.json'                        "$pwa npm-audit stack-build test-check"
    'pwa/test/walkthrough/fixtures/fake.mjs'  "$pwa cargo-test"
    'deploy/tunneld.service'                  'unit-claims cargo-test'
    'install.sh'                              'unit-claims cargo-test'
    'scripts/lib/config-keys.sh'               'unit-claims cargo-test'
    'scripts/check-registry-closures.mjs'     'registry-closures'
    'scripts/check-model-purity.mjs'          'model-purity'
    'scripts/check-units.mjs'                 'unit-claims'
    'scripts/check-test-waits.mjs'            'test-waits test-check'
    'scripts/check-rust-advisories.mjs'       'cargo-audit pwa-unit stack-build'
    'scripts/rust-advisory-policy.mjs'        'cargo-audit pwa-unit stack-build'
    'scripts/tunel-stage.sh'                  'cargo-test'
    'scripts/build-bundle.sh'                 'cargo-test'
    'scripts/release-assets.sh'              'cargo-test'
    'scripts/sign-release.sh'                'cargo-test'
    'deploy/desk-parts.env'                   'unit-claims cargo-test'
    '.config/nextest.toml'                    'cargo-test'
    'asr/tunel_asr/service.py'                'asr-unit'
    'asr/tests/test_protocol.py'              'asr-unit'
    'scripts/install-asr.sh'                  'asr-unit'
    'scripts/test-install-asr.sh'             'asr-unit'
    'deploy/tunel-asr.service'                'asr-unit cargo-test unit-claims'
    'scripts/check.sh'                        "$all"
    'scripts/test-check.sh'                   "$all"
    'Makefile'                                "$all"
    'README.md'                               ''
    'docs/specs/x.md'                         ''
    'docs/notes.txt'                          ''
    'scripts/update-deploy.sh'                "$all"
    'README.md scripts/check-units.mjs'       'unit-claims'
    'crates/tunel-cp/tests/chat.rs'           'cargo-clippy cargo-fmt cargo-test test-waits'
    'crates/proto/tests/vectors/a.json'       "$rust"
    'crates/tunel-cp/tests/fixtures/fake-claude.sh' "$rust"
    'crates/tunel-cp/tests/fixtures/subagents/a.jsonl' 'cargo-clippy cargo-fmt cargo-test test-waits'
    'crates/tunel-cp/src/lifecycle/tests/marks.rs' "$rust"
    'crates/tunel-cp/src/bin/harness/codex/session/tests/model.rs' "$rust"
    'crates/tunel-cp/src/daemon/transcript/tests.rs' "$rust"
    'crates/tunel-cp/src/bin/tunel-resident/tests.rs' "$rust"
    'pwa/test/cache.test.ts'                  'pwa-unit pwa-typecheck test-waits stack-build'
    'pwa/test/rust-advisory-policy.test.mjs'  'pwa-unit pwa-typecheck test-waits stack-build'
    'pwa/test/views/row.test.ts'              'pwa-unit pwa-typecheck test-waits stack-build'
    'pwa/test/model/refusals.test.ts'         'pwa-unit pwa-typecheck test-waits stack-build'
    'pwa/test/integration/pairing.integration.test.ts' 'pwa-unit pwa-typecheck test-waits stack-build'
    'pwa/test/integration/ws-transport.ts'    "$pwa stack-build"
    'pwa/test/walkthrough/stories.test.ts'    'pwa-walkthrough pwa-typecheck test-waits stack-build'
    'pwa/test/cache.test.ts pwa/test/walkthrough/stories.test.ts' 'pwa-unit pwa-walkthrough pwa-typecheck test-waits stack-build'
    'pwa/test/walkthrough/server.ts'          "$pwa stack-build"
    'pwa/test/device/viewport.test.ts'        'pwa-build pwa-device pwa-typecheck test-waits stack-build'
    'pwa/test/device/screen.ts'               "$pwa stack-build"
    'pwa/test/helpers/test-window.ts'         "$pwa stack-build"
)
# A path is changed by appending to it, except `git-rm:<path>`, a committed
# file deleted, and `git-mv:<from>:<to>`, a committed file renamed: a gate that
# saw only the surviving name would miss what the old one selects.
for ((i = 0; i < ${#cases[@]}; i += 2)); do
    repo="$test_root/affected-$((i / 2))"
    make_repo "$repo"
    base=()
    for path in ${cases[$i]}; do
        case $path in
            git-rm:* | git-mv:*)
                IFS=: read -r how from to <<<"$path"
                mkdir -p "$repo/$(dirname "$from")"
                printf 'fn moved() {}\n' >"$repo/$from"
                git -C "$repo" add "$from"
                git -C "$repo" -c user.name=t -c user.email=t@t commit -qm "add $from"
                base=(HEAD)
                if [[ $how == git-rm ]]; then
                    git -C "$repo" rm -q "$from"
                else
                    mkdir -p "$repo/$(dirname "$to")"
                    git -C "$repo" mv "$from" "$to"
                fi ;;
            *)
                mkdir -p "$repo/$(dirname "$path")"
                printf '# changed\n' >>"$repo/$path" ;;
        esac
    done
    out="$repo.out"
    run_gate "$repo" "$out" '' --affected "${base[@]}" || { cat "$out" >&2; exit 1; }
    ran=$(manifest_from "$out" | sed -n 's/^PASS //p' | sort | xargs)
    expected=$(tr ' ' '\n' <<<"${cases[$i + 1]}" | sort -u | xargs)
    assert_equal "affected by '${cases[$i]}'" "$expected" "$ran"
    [[ ${cases[$i]} != README.md ]] || docs_only_out=$out
    [[ ${cases[$i]} != crates/proto/src/frame.rs ]] || rust_out=$out rust_repo=$repo
    [[ ${cases[$i]} != pwa/src/app.ts ]] || pwa_out=$out
done

# The loop says what it left to the full gate, and only when it did.
device_note='pwa-device was not selected: the full gate runs WebKit before a merge.'
assert_contains "device note for a Rust path" "$device_note" "$rust_out"
if grep -Fq "$device_note" "$pwa_out"; then
    printf 'a run that selected pwa-device said it was not selected\n' >&2
    exit 1
fi

# The loop stops at the first stage with a failure: every static gate still
# runs, and nothing after them does.
out="$test_root/loop-stops.out"
if run_gate "$rust_repo" "$out" cargo-clippy+pwa-walkthrough --affected; then
    printf 'a failing affected run unexpectedly passed\n' >&2
    exit 1
fi
assert_equal "loop-stops last command" 'node||scripts/check-test-waits.mjs' "$(tail -n 1 "$command_log")"
assert_contains "loop-stops manifest" 'NOT-RUN cargo-test (stage static failed)' "$out"
assert_contains "loop-stops manifest" 'NOT-RUN pwa-walkthrough (stage static failed)' "$out"

# --list-selected names the gates and runs nothing; --paths judges the paths
# it is given against the current table.
out="$test_root/list-paths.out"
run_gate "$rust_repo" "$out" '' --list-selected --paths <<<'crates/proto/src/frame.rs' || { cat "$out" >&2; exit 1; }
assert_equal "list-selected --paths" "$(tr ' ' '\n' <<<"$rust")" "$(sort "$out")"
assert_equal "list-selected ran" '' "$(cat "$command_log")"
out="$test_root/list-affected.out"
run_gate "$rust_repo" "$out" '' --list-selected --affected || { cat "$out" >&2; exit 1; }
assert_equal "list-selected --affected" "$(tr ' ' '\n' <<<"$rust")" "$(sort "$out")"
out="$test_root/list-everything.out"
run_gate "$rust_repo" "$out" '' --list-selected --everything || { cat "$out" >&2; exit 1; }
assert_equal "list-selected --everything" "$(tr ' ' '\n' <<<"$all_gates")" "$(cat "$out")"

# A docs-only change runs nothing and says so for every gate.
assert_equal "docs-only manifest" \
    "$(printf 'QUALITY GATE MANIFEST\n'; for g in $all_gates; do printf 'SKIP %s (no changed path selects it)\n' "$g"; done; printf 'QUALITY GATE PASSED\n')" \
    "$(manifest_from "$docs_only_out")"

# No fixture gate above wrote to the enclosing manifest.
assert_equal "enclosing manifest" 'sentinel' "$(cat "$TUNEL_RUN_MANIFEST")"
if [[ $outer_manifest_set == set ]]; then
    export TUNEL_RUN_MANIFEST=$outer_manifest
else
    unset TUNEL_RUN_MANIFEST
fi

# check-test-waits.mjs on a fixture tree: the flagged lines, and nothing else.
lint="$test_root/lint"
clean="$test_root/lint-clean"
mkdir -p "$lint/crates/a/tests/nested" "$lint/crates/tunel-cp/src/bin" "$lint/crates/proto/src" "$lint/pwa/test/walkthrough"
cat >"$lint/crates/a/tests/nested/t.rs" <<'EOF'
fn a() {
    std::thread::sleep(Duration::from_millis(10));
    tokio::time::sleep(Duration::from_millis(10)).await;
    sleep(Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(5);
    // thread::sleep(Duration::from_millis(10)) in a comment
    window(Duration::from_millis(300), "nothing is sent while stopped");
    wait("the row", || probe());
    let started = Instant::now();
}
EOF
cat >"$lint/crates/tunel-cp/src/bin/tunel-resident.rs" <<'EOF'
fn product() { std::thread::sleep(RECONNECT_INTERVAL); }
#[cfg(test)]
fn helper() { let until = Instant::now() + RELAY_TIMEOUT; }
#[cfg(test)]
mod tests {
    fn t() { thread::sleep(Duration::from_millis(5)); }
}
EOF
printf 'pub fn window(d: Duration) { std::thread::sleep(d); }\nlet end = Instant::now() + WAIT;\n' \
    | tee "$lint/crates/proto/src/testing.rs" >"$lint/crates/tunel-cp/src/testing.rs"
cat >"$lint/pwa/test/walkthrough/s.test.ts" <<'EOF'
await new Promise((r) => setTimeout(r, 1500));
const settle = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
await new Promise((resolve) => setTimeout(resolve, 300));
await testWindow(300, 'no frame arrives');
await new Promise((r) => setTimeout(r, 300)); window(300, 'the Rust word is not the PWA one');
await page.waitForTimeout(200);
await screen.page.waitForTimeout(150);
const timer = setTimeout(() => child.kill('SIGKILL'), 1000);
EOF
# The wait cores: testWindow's body and until's tick are exempt, and nothing
# beside them -- a second sleeping function in the helper file, or a call to
# the tick outside `until`, is flagged. The clean tree holds them alone.
mkdir -p "$lint/pwa/test/helpers" "$clean/pwa/test/helpers" "$clean/pwa/test/walkthrough"
cat >"$clean/pwa/test/helpers/test-window.ts" <<'EOF'
export async function testWindow(ms: number, why: string): Promise<void> {
  void why;
  await new Promise<void>((resolve) => { setTimeout(resolve, ms); });
}
EOF
cat >"$clean/pwa/test/walkthrough/server.ts" <<'EOF'
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
export async function until<T>(what: string, f: () => T): Promise<T> {
  for (;;) {
    const v = await f();
    if (v) return v;
    await sleep(25);
  }
}
EOF
cat "$clean/pwa/test/helpers/test-window.ts" - >"$lint/pwa/test/helpers/test-window.ts" <<'EOF'
export async function nap(ms: number): Promise<void> {
  await new Promise<void>((resolve) => { setTimeout(resolve, ms); });
}
EOF
cat "$clean/pwa/test/walkthrough/server.ts" - >"$lint/pwa/test/walkthrough/server.ts" <<'EOF'
export async function settle(): Promise<void> {
  await sleep(100);
}
EOF
# Reaching the real system manager: a process-wide PATH and a named
# /usr/bin/systemctl are flagged in tests and in-source test modules; a
# child-scoped environment, a comparison and a comment are not.
cat >"$lint/crates/a/tests/path.rs" <<'EOF'
std::env::set_var("PATH", fake);
env::set_var( "PATH", fake);
std::env::remove_var("PATH");
Command::new("x").env("PATH", fake);
// std::env::set_var("PATH", fake) in a comment
let real = "/usr/bin/systemctl";
std::env::set_var("PATH_EXTRA", x);
std::env::set_var(
    "PATH",
    format!("{}:{}", fake.display(), previous),
);
std::env::remove_var(
    "PATH"
);
EOF
cat >"$lint/pwa/test/path.test.ts" <<'EOF'
process.env.PATH = `${dir}:${process.env.PATH}`;
process.env['PATH'] = dir;
process.env.PATH += ':/x';
delete process.env.PATH;
spawnSync('x', [], { env: { ...process.env, PATH: dir } });
if (process.env.PATH === undefined) skip();
execFileSync('/bin/systemctl', ['--user', 'show']);
vi.stubEnv('PATH', dir);
vi.stubEnv("PATH", dir);
Object.assign(process.env, {
  FAKE: '1',
  PATH: `${dir}:${process.env.PATH}`,
});
vi.stubEnv('HOME', dir);
Object.assign(process.env, { HOME: dir });
EOF
mkdir -p "$lint/crates/a/src"
cat >"$lint/crates/a/src/lib.rs" <<'EOF'
fn product() { std::env::set_var("PATH", "/opt"); }
#[cfg(test)]
mod tests {
    fn t() { std::env::set_var("PATH", fake); }
    fn u() { std::thread::sleep(D); }
}
EOF
# In-source test modules are found by walking each crate's modules from its
# root: `#[cfg(test)] mod x;` reaches x's file and every `mod child;` below it,
# and an inline test module is one under any name. A module declared without
# `#[cfg(test)]` is product code and is not scanned.
mkdir -p "$lint/crates/b/src/engine/tests" "$lint/crates/b/src/plain"
printf '#[cfg(test)]\nmod tests;\nmod engine;\nmod other;\nmod plain;\n' >"$lint/crates/b/src/lib.rs"
printf 'fn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/b/src/tests.rs"
printf '#[cfg(test)]\nmod tests;\n' >"$lint/crates/b/src/engine.rs"
printf 'mod deep;\n' >"$lint/crates/b/src/engine/tests/mod.rs"
printf 'fn quiet() {}\nfn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/b/src/engine/tests/deep.rs"
cat >"$lint/crates/b/src/other.rs" <<'EOF'
#[cfg(test)]
mod named_tests {
    fn t() { std::env::set_var("PATH", f); }
}
EOF
printf 'mod helpers;\n' >"$lint/crates/b/src/plain.rs"
printf 'fn p() { std::env::set_var("PATH", "/opt"); }\n' >"$lint/crates/b/src/plain/helpers.rs"
# A file loaded through `#[path]` keeps its child modules beside it, as rustc
# has it, whichever of the two files the scan reaches first: here the loaded
# file declares a test module of its own.
mkdir -p "$lint/crates/c/src"
printf '#[cfg(test)]\n#[path = "suite.rs"]\nmod tests;\n' >"$lint/crates/c/src/lib.rs"
printf '#[cfg(test)]\nmod child;\n' >"$lint/crates/c/src/suite.rs"
printf 'fn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/c/src/child.rs"
# One file included both ways has two sets of children: under its own name
# they are in the directory named after it, and through `#[path]` beside it.
mkdir -p "$lint/crates/d/src/suite"
printf '#[cfg(test)]\nmod suite;\n#[cfg(test)]\n#[path = "suite.rs"]\nmod alternate;\n' >"$lint/crates/d/src/lib.rs"
printf 'mod child;\n' >"$lint/crates/d/src/suite.rs"
printf 'fn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/d/src/child.rs"
printf 'fn quiet() {}\nfn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/d/src/suite/child.rs"
# The same holds when the file included both ways is product code that
# declares the test module itself.
mkdir -p "$lint/crates/e/src/prod"
printf 'mod prod;\n#[path = "prod.rs"]\nmod alternate;\n' >"$lint/crates/e/src/lib.rs"
printf '#[cfg(test)]\nmod tests;\n' >"$lint/crates/e/src/prod.rs"
printf 'fn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/e/src/tests.rs"
printf 'fn quiet() {}\nfn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/e/src/prod/tests.rs"
# A file is a test only by a route that exists. Here `suite.rs` is included
# through `#[path]` alone, so its test module is `child.rs` beside it; the
# `suite/child.rs` that an inline module declares is product code and may name
# what a test may not. A module declared inside an inline test module is in
# the directory that module names.
mkdir -p "$lint/crates/f/src/suite" "$lint/crates/f/src/inline_tests"
cat >"$lint/crates/f/src/lib.rs" <<'EOF'
#[cfg(test)]
#[path = "suite.rs"]
mod tests;
mod suite {
    mod child;
}
#[cfg(test)]
mod inline_tests {
    mod deep;
}
EOF
printf '#[cfg(test)]\nmod child;\n' >"$lint/crates/f/src/suite.rs"
printf 'fn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/f/src/child.rs"
printf 'const UNIT_TOOL: &str = "/bin/systemctl";\n' >"$lint/crates/f/src/suite/child.rs"
printf 'fn quiet() {}\nfn t() { std::env::set_var("PATH", fake); }\n' >"$lint/crates/f/src/inline_tests/deep.rs"
expected_lint=$(cat <<'EOF'
crates/a/tests/nested/t.rs:2
crates/a/tests/nested/t.rs:3
crates/a/tests/nested/t.rs:4
crates/a/tests/nested/t.rs:5
pwa/test/walkthrough/s.test.ts:1
pwa/test/walkthrough/s.test.ts:2
pwa/test/walkthrough/s.test.ts:3
pwa/test/walkthrough/s.test.ts:5
pwa/test/walkthrough/s.test.ts:6
pwa/test/walkthrough/s.test.ts:7
pwa/test/helpers/test-window.ts:6
pwa/test/walkthrough/server.ts:1
crates/tunel-cp/src/bin/tunel-resident.rs:6
crates/a/tests/path.rs:1
crates/a/tests/path.rs:2
crates/a/tests/path.rs:3
crates/a/tests/path.rs:6
crates/a/tests/path.rs:8
crates/a/tests/path.rs:12
pwa/test/path.test.ts:1
pwa/test/path.test.ts:2
pwa/test/path.test.ts:3
pwa/test/path.test.ts:4
pwa/test/path.test.ts:7
pwa/test/path.test.ts:8
pwa/test/path.test.ts:9
pwa/test/path.test.ts:10
crates/a/src/lib.rs:4
crates/b/src/tests.rs:1
crates/b/src/engine/tests/deep.rs:2
crates/b/src/other.rs:3
crates/c/src/child.rs:1
crates/d/src/child.rs:1
crates/d/src/suite/child.rs:2
crates/e/src/tests.rs:1
crates/e/src/prod/tests.rs:2
crates/f/src/child.rs:1
crates/f/src/inline_tests/deep.rs:2
EOF
)
out="$test_root/lint.out"
if "$real_node" "$repo_root/scripts/check-test-waits.mjs" "$lint" >"$out" 2>&1; then
    printf 'test-waits passed a tree full of sleeps\n' >&2
    exit 1
fi
assert_equal "test-waits findings" "$(sort <<<"$expected_lint")" "$(grep -oE '^[^ ]+:[0-9]+' "$out" | sort)"

# The shim's test module moved into files of its own keeps the sleep and
# deadline rules: `#[path]` is followed, and so is each child module.
lint_ext="$test_root/lint-ext"
mkdir -p "$lint_ext/crates/tunel-cp/src/bin/tunel-resident/tests"
printf 'fn product() {}\n#[cfg(test)]\n#[path = "tunel-resident/tests/mod.rs"]\nmod tests;\n' \
    >"$lint_ext/crates/tunel-cp/src/bin/tunel-resident.rs"
printf 'mod contract;\nfn a() { window(D, "quiet"); }\n' \
    >"$lint_ext/crates/tunel-cp/src/bin/tunel-resident/tests/mod.rs"
printf 'fn t() {\n    thread::sleep(Duration::from_millis(5));\n}\n' \
    >"$lint_ext/crates/tunel-cp/src/bin/tunel-resident/tests/contract.rs"
out="$test_root/lint-ext.out"
if "$real_node" "$repo_root/scripts/check-test-waits.mjs" "$lint_ext" >"$out" 2>&1; then
    printf 'test-waits passed a sleep in a test module moved into its own file\n' >&2
    exit 1
fi
assert_equal "test-waits findings in external test modules" \
    "crates/tunel-cp/src/bin/tunel-resident/tests/contract.rs:2" "$(grep -oE '^[^ ]+:[0-9]+' "$out" | sort)"

# A test module whose file cannot be found fails the gate: its tests would
# otherwise go unscanned without a word.
lint_gone="$test_root/lint-gone"
mkdir -p "$lint_gone/crates/a/src"
printf '#[cfg(test)]\nmod gone;\n' >"$lint_gone/crates/a/src/lib.rs"
out="$test_root/lint-gone.out"
if "$real_node" "$repo_root/scripts/check-test-waits.mjs" "$lint_gone" >"$out" 2>&1; then
    printf 'test-waits passed a test module it could not find\n' >&2
    exit 1
fi
assert_equal "test-waits on a missing test module" \
    "crates/a/src/lib.rs:2: mod gone; -> crates/a/src/gone/mod.rs" "$(head -n 1 "$out")"

mkdir -p "$clean/crates/a/tests" "$clean/pwa/test"
printf 'fn a() { wait("x", || probe()); }\n' >"$clean/crates/a/tests/t.rs"
printf "await until(() => ready(), 'ready');\n" >"$clean/pwa/test/t.test.ts"
printf "const r = spawnSync('x', [], { env: { ...process.env, PATH: dir } });\n" >"$clean/pwa/test/env.test.ts"
out="$test_root/lint-clean.out"
"$real_node" "$repo_root/scripts/check-test-waits.mjs" "$clean" >"$out" 2>&1 || { cat "$out" >&2; exit 1; }

# A tree whose only fault is a process-wide PATH still fails the gate.
path_only="$test_root/lint-path-only"
mkdir -p "$path_only/crates/a/tests"
printf 'fn a() { std::env::set_var("PATH", fake); }\n' >"$path_only/crates/a/tests/t.rs"
if "$real_node" "$repo_root/scripts/check-test-waits.mjs" "$path_only" >"$test_root/lint-path-only.out" 2>&1; then
    printf 'test-waits passed a test that sets PATH for its whole process\n' >&2
    exit 1
fi

# Each missing prerequisite is isolated from the others and scoped to cargo-test.
for missing in minisign socat python3; do
    missing_bin="$test_root/no-$missing"
    mkdir -p "$missing_bin"
    for tool in bash dirname; do
        ln -s "$(command -v "$tool")" "$missing_bin/$tool"
    done
    for tool in cargo minisign socat python3; do
        [[ $tool != "$missing" ]] || continue
        printf '#!/bin/bash\nexit 0\n' >"$missing_bin/$tool"
        chmod +x "$missing_bin/$tool"
    done
    out="$test_root/no-$missing.out"
    status=0
    PATH="$missing_bin" CARGO_HOME="$test_root" /bin/bash "$repo_root/scripts/preflight.sh" cargo-test >"$out" 2>&1 || status=$?
    assert_equal "missing $missing exit" 3 "$status"
    assert_contains "missing $missing diagnostic" "preflight: cargo-test: $missing is not on PATH" "$out"
    assert_contains "missing $missing fix" "sudo apt-get install $missing" "$out"
    assert_equal "only missing $missing reported" 1 "$(wc -l <"$out")"
    PATH="$missing_bin" CARGO_HOME="$test_root" /bin/bash "$repo_root/scripts/preflight.sh" cargo-fmt >"$out" 2>&1
    assert_equal "$missing unneeded outside cargo-test" '' "$(cat "$out")"
done

# A preinstalled host tool must not conceal its omission from hosted Quality.
quality_apt=$(sed -n 's/^ *sudo apt-get update && sudo apt-get install -y //p' "$repo_root/.github/workflows/quality.yml")
if [[ " $quality_apt " != *' socat '* ]]; then
    printf 'Quality must explicitly install socat for stage transport tests\n' >&2
    exit 1
fi

bash "$repo_root/scripts/test-run.sh"

printf 'test-check: PASS\n'

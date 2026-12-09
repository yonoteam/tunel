#!/usr/bin/env bash
#
# Known gap, deliberate: this fixture does not emit a `{"type":"result"}` after
# an ordinary echoed message, while the real harness emits one after every turn
# (measured, 30 August 2026). The shim
# clears its "a turn is running" flag on exactly that record, so any test here
# that came to depend on turn state would see a session that is permanently
# busy.
#
# It is left alone because the tests that use this fixture read the raw
# `ShimToCp` stream in strict order, and an extra record would reorder what they
# assert on for no gain — the compaction stories live in the walkthrough, whose
# own fixture does emit it. Change this the moment a test here needs turn state.
# Stand-in for `claude` in shim tests: emits the same record shapes the real
# harness emits on --output-format stream-json, and echoes back whatever it
# read on stdin so the test can prove messages are delivered.
#
# Context usage and compaction: answering the shim's `get_context_usage` poll
# (written at spawn, after `init` and after every `result`)
# is opt-in (`FAKE_CLAUDE_CONTEXT_POLLS=1`) because several tests here read
# this fixture's output in a fixed sequence, and an unconditional reply would
# insert an unasked-for `ContextUsage` message into the middle of it. A user
# message whose text is exactly `/compact` always runs the measured sequence,
# because nothing here ever sends that text by accident. Both are measured,
# Claude Code 2.1.251
# (30 August 2026), and
# `FAKE_CLAUDE_COMPACT_RESULT=failed` swaps in the measured failure shape.
set -euo pipefail

# A shebang-interpreted script never carries its own name in argv[0] — the
# kernel replaces it with the interpreter's, here "bash" — while a compiled
# harness invoked directly always does. Re-exec once under this script's own
# basename so a process scan matching argv[0] against the configured harness
# binary sees the same shape here as it would for the real one.
if [ "${FAKE_CLAUDE_REEXEC:-}" != "1" ]; then
  FAKE_CLAUDE_REEXEC=1 exec -a "$(basename "$0")" bash "$0" "$@"
fi

# Stays in the process table under its own argv so a test can ask whether the
# harness is holding a session. Nothing else in the fixture reads this flag.
for arg in "$@"; do
  if [ "$arg" = "--hold-open" ]; then
    sleep 30 &
    wait
    exit 0
  fi
done

# Field names and shape are measured, not guessed.
respond_context_usage() {
    local line="$1" request_id
    request_id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
    printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"totalTokens":%s,"rawMaxTokens":%s,"percentage":%s,"autoCompactThreshold":%s,"isAutoCompactEnabled":%s}}}\n' \
        "$request_id" \
        "${FAKE_CLAUDE_CONTEXT_USED:-12345}" \
        "${FAKE_CLAUDE_CONTEXT_WINDOW:-200000}" \
        "${FAKE_CLAUDE_CONTEXT_PCT:-6}" \
        "${FAKE_CLAUDE_CONTEXT_THRESHOLD:-194000}" \
        "${FAKE_CLAUDE_CONTEXT_AUTO_COMPACT:-true}"
}

# The measured record sequence for a `/compact` message — see the header.
# `FAKE_CLAUDE_COMPACT_RESULT=failed` swaps in the measured failure shape,
# which carries a `compact_error` sentence and never a `compact_boundary`:
# nothing was actually compacted, so there is nothing to report the shape of.
emit_compact() {
    printf '%s\n' '{"type":"system","subtype":"status","status":"compacting"}'
    if [ "${FAKE_CLAUDE_COMPACT_RESULT:-success}" = "failed" ]; then
        printf '{"type":"system","subtype":"status","status":null,"compact_result":"failed","compact_error":"%s"}\n' \
            "${FAKE_CLAUDE_COMPACT_ERROR:-Not enough messages to compact.}"
    else
        printf '%s\n' '{"type":"system","subtype":"status","status":null,"compact_result":"success"}'
        printf '{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":%s,"post_tokens":%s}}\n' \
            "${FAKE_CLAUDE_COMPACT_PRE_TOKENS:-41391}" \
            "${FAKE_CLAUDE_COMPACT_POST_TOKENS:-3716}"
    fi
    printf '%s\n' '{"type":"result","subtype":"success"}'
}

printf '%s\n' '{"type":"system","subtype":"init","session_id":"fake-session-1"}'
# Not valid JSON: proves a malformed line from the harness is still forwarded
# as a trace record rather than silently dropped.
printf '%s\n' 'not json at all'
# -t bounds each read: the shim holds the harness's stdin open for its whole
# life (nothing ever sends it a real EOF — there is no stop verb in this
# contract), so the fixture finishes on its own after a beat of silence
# instead of waiting for a close that never comes.
while IFS= read -r -t 2 line; do
    # The shim also writes its own control requests onto this same stdin (a
    # context-usage poll, sent after `init` and after every `result`) rather
    # than only ever forwarding what the operator typed. Those are not a turn
    # and must not be echoed back as one, or a poll that lands between two
    # real messages reorders what this fixture reports seeing.
    case "$line" in
        # The shim builds this line with `serde_json::json!`, and this workspace
        # does not enable serde_json's `preserve_order`, so its object map is a
        # `BTreeMap` and the keys come out **alphabetically**: `request`,
        # `request_id`, `type`. A pattern requiring `"type"` before `"subtype"`
        # therefore never matches, and the poll is swallowed in silence — the
        # fixture answers nothing, the gauge never gets a number, and every
        # story about a reported percentage fails for a reason that looks like
        # a broken shim.
        #
        # The real harness parses JSON, where key order means nothing. A fixture
        # that is order-sensitive about valid JSON is stricter than the thing it
        # stands in for, which is its own kind of lie.
        #
        # The subtype alone is enough to recognise it: nothing else this shim
        # ever writes carries that string.
        *'"subtype":"get_context_usage"'*)
            if [ "${FAKE_CLAUDE_CONTEXT_POLLS:-}" = "1" ]; then
                respond_context_usage "$line"
            fi
            continue
            ;;
        # The catalogue request (`launch_models/claude.rs`), answered with
        # Claude 2.1.332's measured catalogue. The control plane sends it on
        # the launch wheel's short start, and a resident's shim sends it at
        # spawn, after its first context poll and before any message.
        *'"subtype":"list_models"'*)
            cat "$(dirname "$0")/claude-catalog-2.1.332.json"
            continue
            ;;
        *'"type":"control_request"'*) continue ;;
    esac
    text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
    if [ "$text" = "/compact" ]; then
        emit_compact
        continue
    fi
    printf '{"type":"assistant","saw_stdin":"%s"}\n' "$text"
done
printf '%s\n' '{"type":"result","subtype":"success"}'

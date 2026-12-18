#!/usr/bin/env bash
# The walkthrough's stand-in for `claude`: emits the record shapes the real
# harness emits under --output-format stream-json, and answers every message it
# is handed.
#
# Unlike the shim fixtures it never times its own read out. The stories it
# serves are about a session that sits idle waiting for its user — a fixture
# that ended after a couple of quiet seconds would make the resident exit
# before the story got to the interesting part, and the bug being reproduced
# only exists while a resident is idle.
#
# ## Context usage and compaction
#
# The shim (`harness/claude.rs`) polls this fixture's stdin with a
# `get_context_usage` control request at spawn — before this fixture has
# printed anything — and again after `init` and after every `result`; that is
# committed behaviour, not something this fixture opts into. Left
# unanswered by default, exactly as before this fixture knew the poll existed:
# every existing story relies on nothing arriving in reply to a poll it never
# asked to see, and answering unconditionally would insert an unasked-for
# `ContextUsage` message into the stream a story built around a fixed sequence
# of records. `FAKE_CLAUDE_CONTEXT_POLLS=1` opts a story in; the numbers
# themselves come from `FAKE_CLAUDE_CONTEXT_USED`, `_WINDOW`, `_PCT`,
# `_THRESHOLD` and `_AUTO_COMPACT`, all with defaults so a story only has to
# set the ones it cares about. Shapes and field names are measured, Claude Code
# 2.1.251 (30 August 2026).
#
# A user message whose text is exactly `/compact` runs the measured success
# sequence (30 August 2026):
# `status: "compacting"`, then `status: null` with `compact_result`, then (on
# success only) `compact_boundary` with `compact_metadata`, then a `result`.
# `FAKE_CLAUDE_COMPACT_RESULT=failed` swaps in the measured failure shape
# instead — `compact_result: "failed"` with a `compact_error` sentence — so a
# story can exercise both paths.
set -euo pipefail

# A shebang-interpreted script never carries its own name in argv[0] — the
# kernel replaces it with the interpreter's, here "bash" — while a compiled
# harness invoked directly always does. Re-exec once under this script's own
# basename so the control plane's process scan, which matches argv[0] against
# the configured harness binary before it will call a session held, sees the
# same shape here as it would for the real harness.
if [ "${FAKE_HARNESS_REEXEC:-}" != "1" ]; then
  FAKE_HARNESS_REEXEC=1 exec -a "$(basename "$0")" bash "$0" "$@"
fi

# Stands in the process table under its own argv and says nothing, which is
# what a terminal holding a handed-off session looks like to that scan. Nothing
# else in this fixture reads the flag.
for arg in "$@"; do
  if [ "$arg" = "--hold-open" ]; then
    # A second at a time, and never forever: the caller kills this, but a
    # killed shell abandons whatever it was waiting on, so a long single sleep
    # would outlive the run as an orphan. The bound is the backstop for a story
    # that dies before it can kill this itself.
    for _ in $(seq 120); do sleep 1; done
    exit 0
  fi
done

# ## The model
#
# The alias this session is running, in the vocabulary `--model` and `/model`
# take. Measured on the real harness, 31 August 2026: a bare
# session reports `claude-opus-5`, `--model sonnet` is honoured on a launch and
# on a resume, and a `/model <name>` message answers with a sentence and moves
# the model from the *next* turn on, never the current one.
#
# Read off argv rather than an environment variable on purpose: `--model` is
# the argument the shim actually passes when the control plane has a stored
# choice to re-apply, so a story that stops a session and picks it back up is
# reading the real relaunch path here and not a knob a test set for itself.
MODEL_ALIAS=opus
_prev=""
for arg in "$@"; do
    if [ "$_prev" = "--model" ]; then MODEL_ALIAS="$arg"; fi
    _prev="$arg"
done

# `--replay-user-messages`, which the shim passes only where echo acceptance
# is on: Claude then writes every line it reads on stdin back to stdout as a
# `type:"user"` record with the same `message`, `parent_tool_use_id: null`
# and `isReplay: true` (measured on 2.1.332, 30 November 2026). Read off argv
# for the same reason `--model` is: it is the flag the shim actually passes.
REPLAY_INPUT=0
for arg in "$@"; do
    if [ "$arg" = "--replay-user-messages" ]; then REPLAY_INPUT=1; fi
done

# The stack id prevents collisions across walkthrough stacks, and this
# process suffix prevents two independent residents in the same stack from
# accidentally sharing one fake transcript. A resumed terminal must keep the
# exact id it was handed, so `--resume` takes precedence over the initial id.
SESSION_ID="${FAKE_SESSION_ID:-walkthrough-session}-$$"
_prev=""
for arg in "$@"; do
    if [ "$_prev" = "--resume" ]; then SESSION_ID="$arg"; break; fi
    _prev="$arg"
done

# The 8×8 PNG an image Read was measured on (75 bytes), as the harness
# encodes it; the read-an-image triggers carry it.
DOT_PNG='iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC'

# `opus` -> `claude-opus-5`. The harness answers in full ids and is switched by
# aliases, so the reported id never equals the alias that was asked for. A
# name that already looks like an id is reported unchanged.
#
# `FAKE_CLAUDE_RESOLVED_MODELS=1` reports each alias as the `resolvedModel`
# Claude 2.1.332's catalogue gives it (the catalogue `list_models` answers
# below), so `opus` runs `claude-opus-5-5` and the sheet can name it Opus 5.5.
reported_model() {
    if [ "${FAKE_CLAUDE_RESOLVED_MODELS:-}" = "1" ]; then
        case "$1" in
            opus) printf 'claude-opus-5-5'; return ;;
            sonnet) printf 'claude-sonnet-5-5'; return ;;
            haiku) printf 'claude-haiku-5-5'; return ;;
            fable) printf 'claude-fable-5-2'; return ;;
        esac
    fi
    case "$1" in
        claude-*) printf '%s' "$1" ;;
        *) printf 'claude-%s-5' "$1" ;;
    esac
}

# `sonnet` -> `Sonnet 5`: the display name the measured answer quotes back.
display_model() {
    if [ "${FAKE_CLAUDE_RESOLVED_MODELS:-}" = "1" ]; then
        case "$1" in
            opus) printf 'Opus 5.5'; return ;;
            sonnet) printf 'Sonnet 5.5'; return ;;
            haiku) printf 'Haiku 5.5'; return ;;
            fable) printf 'Fable 5.2'; return ;;
        esac
    fi
    case "$1" in
        opus) printf 'Opus 5' ;;
        sonnet) printf 'Sonnet 5' ;;
        haiku) printf 'Haiku 5' ;;
        fable) printf 'Fable 5' ;;
        *) printf '%s' "$1" ;;
    esac
}

# The `init` record. Emitted once at start-up and again at the head of every
# turn, because the real harness does both — and `model` is the only place it
# ever states which model it is running, so the head of the *next* turn is
# where a switch confirms itself. The shim reads this field
# (`harness/claude.rs`), and until this fixture carried one nothing in the
# walkthrough had ever exercised the code that does.
emit_init() {
    printf '{"type":"system","subtype":"init","session_id":"%s","model":"%s"}\n' \
        "$SESSION_ID" "$(reported_model "$MODEL_ALIAS")"
}

# A slow start, on request: `FAKE_CLAUDE_START_DELAY_MS` holds this fixture
# silent for that long before its first line. A resident reads Starting until
# its harness speaks, and the control plane refuses a chat to a resident whose
# shim has not connected yet, so this widens the window between `tunel-cp
# start` returning and the resident being able to take a message — the window
# a story that sends too early falls into. Bounded by the knob itself; unset,
# nothing waits. Whatever arrives on stdin meanwhile stays in the pipe.
if [ -n "${FAKE_CLAUDE_START_DELAY_MS:-}" ]; then
    sleep "$(awk -v ms="$FAKE_CLAUDE_START_DELAY_MS" 'BEGIN { printf "%.3f", ms / 1000 }')"
fi

emit_init

# The answer to a permission request, coming back down stdin the way the real
# harness receives one, said back into the trace so a story can read what the
# *harness* was handed rather than what the phone drew for itself. Without this
# the whole round trip would end silently.
#
# Both fields are reported because the two decisions travel differently.
# `behavior` is the whole of an allow or a deny; an answer has no channel of its
# own — it reaches the model as the `message` of a deny — so a story that only
# read the behaviour could not tell an answer from a refusal, which is the one
# distinction the question card exists to make.
report_decision() {
    local line="$1" behavior message
    behavior=$(printf '%s' "$line" | sed -n 's/.*"behavior":"\([^"]*\)".*/\1/p')
    message=$(printf '%s' "$line" | sed -n 's/.*"message":"\([^"]*\)".*/\1/p')
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"decision-was-%s%s"}]}}\n' \
        "$behavior" "${message:+ | $message}"
}

# A permission request, in the shape the real harness emits on its control
# channel when `--permission-prompt-tool stdio` is in effect. The shim diverts
# it to the control plane rather than tracing it.
emit_permission_request() {
    printf '{"type":"control_request","request_id":"walkthrough-req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"echo the-command-in-question"},"description":"Say hi","decision_reason_type":"rule","tool_use_id":"toolu_1"}}\n'
}

# The same request, with an always-allow rule offered and
# `suppress_always_allow_rule: true`: Claude says it will not save that rule
# if the answer carries it, so the phone must not offer it.
emit_permission_request_without_rule() {
    printf '{"type":"control_request","request_id":"walkthrough-req-7","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"echo the-command-in-question"},"description":"Say hi","decision_reason_type":"rule","tool_use_id":"toolu_7","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"echo:*"}],"behavior":"allow","destination":"localSettings"}],"suppress_always_allow_rule":true}}\n'
}

# Answers this shim's own `get_context_usage` poll — see the header for why
# this is opt-in. The four numbers a sheet needs, plus `isAutoCompactEnabled`,
# which governs whether the fifth (the threshold) means anything at all
# (`harness/claude.rs::project_context_usage`). Field names and the response's
# shape are measured, not guessed.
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

# The answer to the usage check's `get_usage` — see `handle_line`.
respond_usage() {
    local line="$1" request_id asks=1
    request_id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
    if [ -n "${FAKE_CLAUDE_USAGE_JOURNAL:-}" ]; then
        printf '%s\n' "$request_id" >> "$FAKE_CLAUDE_USAGE_JOURNAL"
        asks=$(wc -l < "$FAKE_CLAUDE_USAGE_JOURNAL")
    fi
    printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"subscription_type":"pro","rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":60,"resets_at":"2026-10-20T17:19:59.556305+00:00"},"seven_day":{"utilization":%s,"resets_at":"2026-10-21T16:59:59.556326+00:00"}}}}}\n' \
        "$request_id" "$((85 + asks))"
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
    # Carrying a `result` string and a duration, because the real record does —
    # every one of the four captured on
    # 30 August 2026 has both. The trace
    # view's `resultItem` returns null without the string, and the row then
    # draws as "unrecognised record": a fixture that omits it puts a defect on
    # the screen in every transcript, which no assertion here was looking at.
    # It was found by opening a screenshot.
    # Claude since then also names the command: the live compaction of 27
    # November 2026 ended with `"local_command": "compact"` and an empty
    # `result`, and the conversation draws nothing for that record, because
    # the compaction's own bubble says it.
    printf '%s\n' '{"type":"result","subtype":"success","result":"","local_command":"compact","duration_ms":51259}'
}

# The measured answer to a `/model <name>` message: an assistant message and a
# `result` carrying the same sentence, which is the record the shim reads the
# outcome out of. The new model does **not** appear in what this session
# reports until the head of the next turn — the switch is "for this session
# only" and takes effect on the turn after the one that asked for it, which is
# the whole reason the phone draws a pending arrow rather than claiming the new
# model the instant the tap lands.
#
# Only the success shape is reproduced. What the real harness answers for a
# name it does not know was never captured, and a fixture that invented one
# would let a test pass by matching the guess — the control plane refuses an
# unoffered model before it ever reaches a harness, which is the reachable path
# and the one the stories exercise.
emit_model_switch() {
    local name="$1" sentence
    sentence="Set model to \`$(display_model "$name")\` for this session only"
    MODEL_ALIAS="$name"
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$sentence"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","duration_ms":1741}\n' "$sentence"
}

# Parks until the operator's decision arrives — which is what the real harness
# does, and the reason the approval broker exists at all: the tool does not run
# and the turn does not continue until a control response reaches stdin. A
# fixture that answered its message anyway would let a story pass while the
# resident was never actually held, so the echo for the message that asked is
# printed on the far side of this and a story can assert it was not printed
# before.
#
# Anything else that arrives meanwhile is still serviced, because a real harness
# demultiplexes its stdin: a chat sent to a session that is waiting on a card
# must not be swallowed as the answer to it.
await_decision() {
    local line
    while IFS= read -r line; do
        case "$line" in
            *'"type":"control_response"'*)
                report_decision "$line"
                return 0
                ;;
        esac
        handle_line "$line"
    done
    # stdin ended while the harness was waiting; there is nothing left to say.
    exit 0
}

# A reply per message, in the shape the trace view renders as an assistant
# line, so a story can assert on what the user would actually read rather than
# on a record only a test could love.
handle_line() {
    local line="$1" text
    # A decision arriving while nothing is parked on one — a second tap, or an
    # expiry after the turn it belonged to ended. It is not a message, so it
    # never reaches the echo below.
    case "$line" in
        *'"type":"control_response"'*)
            report_decision "$line"
            return 0
            ;;
        # Matched as two independent substrings, never as one ordered glob.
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
        # The control plane's own usage check (`crates/tunel-cp/src/usage.rs`),
        # which starts this fixture directly with the lean argv and asks before
        # any turn. Answered in the measured shape
        # (`crates/tunel-cp/tests/fixtures/usage/claude-get-usage.json`), and
        # counted in `FAKE_CLAUDE_USAGE_JOURNAL` when a stack names one: the
        # weekly share goes up by one per check the stack has seen, so a story
        # can tell a new reading from the one before it. Matched before
        # `get_context_usage`, which this string is not a substring of.
        *'"subtype":"get_usage"'*)
            respond_usage "$line"
            return 0
            ;;
        # The launch picker's catalogue request (`launch_models/claude.rs`),
        # sent the same way on the same lean start. Answered with Claude
        # 2.1.332's measured catalogue, the one the control plane's own tests
        # read, so the wheel shows its display names.
        *'"subtype":"list_models"'*)
            cat "$(dirname "$0")/../../../../crates/tunel-cp/tests/fixtures/claude-catalog-2.1.332.json"
            return 0
            ;;
        *'"subtype":"get_context_usage"'*)
            # See the header: unanswered unless a story opts in, so every
            # existing story keeps seeing exactly nothing in reply to a poll
            # it never asked to see.
            if [ "${FAKE_CLAUDE_CONTEXT_POLLS:-}" = "1" ]; then
                respond_context_usage "$line"
            fi
            return 0
            ;;
    esac
    # The replayed copy of a line read on stdin, written before the line is
    # acted on, as Claude does under `--replay-user-messages`.
    if [ "$REPLAY_INPUT" = "1" ] && [[ "$line" == *'"type":"user"'* ]]; then
        printf '%s,"parent_tool_use_id":null,"isReplay":true}\n' "${line%\}}"
    fi
    text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
    if [ -z "$text" ]; then return 0; fi
    if [ -n "${FAKE_CLAUDE_SYNTHETIC_MCP_CALLER:-}" ] && [[ "$text" == *'Fixture coordinator message:'* ]]; then
        # The exact user record is the fake harness's deterministic receipt
        # that it accepted the coordinator injection. The shim consumes it as
        # the matching ResidentMessageOutcome rather than tracing it twice.
        # Under `--replay-user-messages` the replayed copy above is that echo.
        if [ "$REPLAY_INPUT" != "1" ]; then printf '%s\n' "$line"; fi
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Fixture coordinator message received"}]}}\n'
        printf '%s\n' '{"type":"result","subtype":"success","result":"Fixture coordinator message received","duration_ms":12}'
        return 0
    fi
    if [ -n "${FAKE_CLAUDE_SYNTHETIC_MCP_CALLER:-}" ] && [[ "$text" == *fixture:reply-exchange:* ]]; then
        local exchange_id reply_args
        exchange_id=$(printf '%s' "$text" | sed -n 's/.*fixture:reply-exchange:\([A-Za-z0-9-]*\).*/\1/p')
        if [ -z "$exchange_id" ]; then
            printf 'Fixture reply exchange id was not parseable\n' >&2
            return 1
        fi
        reply_args=$(printf '{"exchange_id":"%s","text":"Fixture reply to exchange %s"}' "$exchange_id" "$exchange_id")
        # Return the exact incoming user line so the real Claude shim records
        # the transport-accepted coordinator outcome, then reply over the
        # separate real MCP relay and require the real server's accepted ack.
        if [ "$REPLAY_INPUT" != "1" ]; then printf '%s\n' "$line"; fi
        node "$FAKE_CLAUDE_SYNTHETIC_MCP_CALLER" reply_message "$reply_args" --require-accepted-message >/dev/null
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Fixture reply to exchange %s accepted"}]}}\n' "$exchange_id"
        printf '%s\n' '{"type":"result","subtype":"success","result":"Fixture coordinator reply accepted","duration_ms":12}'
        return 0
    fi
    # Every turn begins with an `init`, as the real harness's does, and that
    # record is where the model in force for this turn is stated. It reports
    # what is running *now*: a `/model` message handled below moves the alias
    # afterwards, so the turn that asks still names the old model and the next
    # one names the new — which is the ordering the phone's arrow depends on.
    emit_init
    if [ "$text" = "/compact" ]; then
        # Its own verb, not a message the generic echo below should ever see:
        # the real harness does not say "echo: /compact" back, it compacts.
        emit_compact
        return 0
    fi
    case "$text" in
        '/model '*)
            # Its own verb for the same reason `/compact` is: the real harness
            # runs this as a local command and does not echo it back.
            emit_model_switch "${text#/model }"
            return 0
            ;;
    esac
    case "$text" in
        'be the path-links resident'|'Which files did you change?')
            # The approved path-link screen's ordinary exchange. Its reply
            # comes from this story's disk fixture; all files still resolve
            # through the real control plane, never through a UI hook.
            if [ -f .path-links-reply.json ]; then
                local path_links_reply
                path_links_reply=$(<.path-links-reply.json)
                if [ "$text" = 'be the path-links resident' ]; then
                    path_links_reply='"Ready. I am working in this folder."'
                fi
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":%s}]}}\n' "$path_links_reply"
                printf '{"type":"result","subtype":"success","result":%s,"duration_ms":12}\n' "$path_links_reply"
                return 0
            fi
            ;;
        *think-slowly*)
            # The model thinking and saying nothing yet: Claude Code 2.1.304's
            # `thinking_tokens` tick, as captured on 20 October 2026
            # (`pwa/test/fixtures/harness-2026-10-20/trace-records.jsonl`).
            # The turn is left open, with no reply and no `result`, so the
            # phone is caught mid-thought; the next message ends it.
            printf '{"type":"system","subtype":"thinking_tokens","estimated_tokens":50,"estimated_tokens_delta":50,"session_id":"%s","uuid":"7c291b4d-c83f-4b7b-b60f-2e93f8d749fd"}\n' "$SESSION_ID"
            return 0
            ;;
        *answer-with-a-table*)
            # A reply written in markdown, the way models write them, and the
            # `result` that repeats it to close the turn.
            table='| File | Kind |\n|---|---|\n| data.csv | CSV data file |\n| run.sh | Shell script |\n\n**There are 2 files.**'
            printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$table"
            printf '{"type":"result","subtype":"success","result":"%s","duration_ms":12}\n' "$table"
            return 0
            ;;
        *speak-in-a-moment*)
            # Speaks after a pause rather than at once, which is the only way a
            # story can arrange for a whole turn's records to be produced while
            # the phone's link is away: the message asking for them has to go
            # down the link that is about to be taken, so the records cannot
            # already be on their way when it goes.
            sleep 1
            for n in 1 2 3; do
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"burst-record-%s"}]}}\n' "$n"
            done
            ;;
        *say-a-lot*)
            # More records than a phone opening the session will be given, so a
            # story can tell "the end of the conversation" from "all of it".
            # Zero-padded because the assertions are substring matches and
            # record-5 is inside record-50.
            #
            # Two things about the count. It is more than twice the opening
            # tail, so what is held back is more than one page: the marker
            # offers a page and the whole conversation only when there is more
            # than a page behind it, and below that the two choices are the
            # same choice and it draws one control. And it is more than the
            # phone's per-channel cache holds, so a walk that loads the whole
            # conversation puts the channel over that bound — which is the
            # condition under which a backfill used to evict the records it had
            # just fetched, spending the bytes and showing none of them.
            for n in $(seq -w 1 600); do
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"record-%s"}]}}\n' "$n"
            done
            ;;
        *work-a-long-time*)
            # A long working session in the shape a real one has, not a run
            # of text records. The mix per turn follows a captured Claude
            # Code trace (11 August 2026):
            # an `init` header, `thinking_tokens` ticks and an empty thinking
            # signature, a sentence before the work, three tool calls each
            # with its result, a hook pair, the reply, the `result` that
            # repeats it, and the account's rate-limit bookkeeping. Of those
            # seventeen records, seven draw nothing on the phone, the six tool
            # rows draw as folded rows, and two are messages a person reads.
            # Turn numbers are zero-padded because the assertions are
            # substring matches.
            for n in $(seq -w 1 40); do
                printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-opus-5","cwd":"/w"}\n' "$SESSION_ID"
                printf '{"type":"system","subtype":"thinking_tokens","estimated_tokens":50,"estimated_tokens_delta":50,"session_id":"%s"}\n' "$SESSION_ID"
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig"}]}}\n'
                printf '{"type":"system","subtype":"thinking_tokens","estimated_tokens":90,"estimated_tokens_delta":40,"session_id":"%s"}\n' "$SESSION_ID"
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"turn-%s-plan"}]}}\n' "$n"
                for k in 1 2 3; do
                    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t%s%s","name":"Bash","input":{"command":"step-%s-%s"}}]}}\n' "$n" "$k" "$n" "$k"
                    printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t%s%s","content":"out-%s-%s"}]}}\n' "$n" "$k" "$n" "$k"
                done
                printf '{"type":"system","subtype":"hook_started","hook_name":"PostToolUse"}\n'
                printf '{"type":"system","subtype":"hook_response","hook_name":"PostToolUse"}\n'
                printf '{"type":"system","subtype":"thinking_tokens","estimated_tokens":130,"estimated_tokens_delta":40,"session_id":"%s"}\n' "$SESSION_ID"
                printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"turn-%s-reply"}]}}\n' "$n"
                printf '{"type":"result","subtype":"success","result":"turn-%s-reply","duration_ms":12}\n' "$n"
                printf '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}\n'
            done
            ;;
        *work-quietly*)
            # Progress reported the way a live Claude Code session does
            # between replies: hundreds of `task_progress` records, none of
            # which draws a row, then one reply. No `task_id`, so the shim
            # keeps them on the conversation's own channel rather than
            # attributing them to a sub-agent. More quiet
            # records than the phone's per-channel cache holds, so a phone
            # that was away while they arrived holds almost nothing readable.
            for n in $(seq -w 1 600); do
                printf '{"type":"system","subtype":"task_progress","description":"step-%s","session_id":"%s"}\n' "$n" "$SESSION_ID"
            done
            printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"quiet-work-done"}]}}\n'
            ;;
        *say-a-long-token*)
            # The defect the operator actually reported, at the size it
            # actually occurs: a signed URL, an encoded blob, a long path.
            # Hundreds of characters with no break opportunity, not the
            # 200,000 of `say-something-enormous` — which is a frame-split
            # fixture, and at that size provokes an engine behaviour no real
            # record ever will. Testing containment only at 200,000 answers a
            # question nobody asked.
            token=$(head -c 380 /dev/zero | tr '\0' 'A')
            printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Fetch it from https://storage.example.com/o/%s?sig=%s"}]}}\n' "$token" "$token"
            ;;
        *say-something-enormous*)
            # Larger than one frame will carry, so the control plane has to
            # split it. The marker it used to produce carried a byte count and
            # nothing a reader could read.
            big=$(head -c 200000 /dev/zero | tr '\0' 'q')
            printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"BEGIN-%s-END"}]}}\n' "$big"
            ;;
        *use-a-tool*)
            # A tool_use record, in the exact shape the real harness emits
            # under --output-format stream-json (see target-check-harness.ts,
            # which renders the same shape, and trace-rows.ts's `blocks()`, which
            # parses it). A story that needs a disclosure on a live trace has
            # no other way to get one — the echo below only ever produces text.
            printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}\n'
            ;;
        *ask-without-a-rule*)
            # A permission request offering a rule Claude says it will not
            # save.
            emit_permission_request_without_rule
            await_decision
            ;;
        *ask-permission*)
            # Asks, and then stops. The echo at the bottom of this function is
            # the rest of the turn, and it does not happen until the operator
            # has answered.
            emit_permission_request
            await_decision
            ;;
        *ask-in-a-moment*)
            # The same request, after a pause, which is the only way a story can
            # arrange for a card to be *produced* while the phone's link is
            # away: the message that asks for it has to go down the link that is
            # about to be taken, so the request cannot already be on its way
            # when it goes. What it proves is that a card reaches a phone that
            # was not there to be told — from the store, on the resubscribe —
            # and is still answerable when it arrives.
            sleep 1
            emit_permission_request
            await_decision
            ;;
        *ask-something-strange*)
            # A control request of a subtype the shim has no projection for.
            # The permission flag is undocumented in the harness's own help, so
            # a version that renames `can_use_tool` or adds a subtype of its own
            # is a real possibility, and every one of those would park the
            # resident forever if the shim did not answer it here and now. The
            # shim refuses it, writes `unknown_control_request` into the trace,
            # and this turn carries on — so the echo below is the proof that
            # nothing was left waiting.
            printf '{"type":"control_request","request_id":"walkthrough-req-5","request":{"subtype":"request_user_dialog","message":"pick a colour"}}\n'
            ;;
        *ask-a-question*)
            # AskUserQuestion, in the shape the real harness emits for it: a
            # `can_use_tool` request that carries no `decision_reason_type` and
            # does carry `requires_user_interaction: true`,
            # which is the difference between a tool asking to run and a model
            # asking a person something — the projection reads the questions out
            # of the input, and the phone draws options rather than Allow/Deny.
            printf '{"type":"control_request","request_id":"walkthrough-req-2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{"questions":[{"question":"Do you prefer tabs or spaces?","header":"Indentation","options":[{"label":"Tabs","description":"Use tab characters for indentation"},{"label":"Spaces","description":"Use space characters for indentation"}],"multiSelect":false}]},"tool_use_id":"toolu_2","requires_user_interaction":true}}\n'
            await_decision
            ;;
        *ask-three-questions*)
            # An `AskUserQuestion` posing three questions, which is the shape a
            # card with a note box is drawn for: three is the ceiling a real
            # Codex `requestUserInput` states for itself, and a Claude card can
            # carry as many as the model asks for. Every question offers options
            # and none of them draws a field of its own — the answer travels
            # back as one joined string with nothing saying which question a
            # typed piece belongs to, so the only place to write anything is the
            # one box at the bottom, about the card as a whole.
            #
            # The answer comes back on the deny message, which `report_decision`
            # says back into the trace whole — so a story can read whether the
            # note arrived labelled as a note or folded into the answer.
            printf '{"type":"control_request","request_id":"walkthrough-req-6","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{"questions":[{"question":"Which database?","header":"Store","options":[{"label":"Postgres","description":"The one already running"},{"label":"SQLite","description":"A file on disk"}],"multiSelect":false},{"question":"Migrate now?","header":"Timing","options":[{"label":"Yes","description":"Before the next deploy"},{"label":"Later","description":"After the freeze"}],"multiSelect":false},{"question":"Connection pooling?","header":"Pool","options":[{"label":"On","description":"Pool connections"},{"label":"Off","description":"One per request"}],"multiSelect":false}]},"tool_use_id":"toolu_3","requires_user_interaction":true}}\n'
            await_decision
            ;;
        *run-a-shell-task*)
            # Petunio's two records, 2026-11-01, in the shapes Claude Code
            # 2.1.312 emits:
            # the owner's own Bash call run as a task, which ends in a
            # task_notification with a "b" id and no usage; and a heartbeat for
            # a call this shim never saw, which it cannot key and leaves
            # unidentified — as heartbeats for the owner's calls were stored
            # before they went to their caller.
            printf '{"type":"assistant","session_id":"%s","parent_tool_use_id":null,"message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_shell_1","name":"Bash","input":{"command":"find . -mmin -5","description":"Find recently active ledgers"}}]}}\n' "$SESSION_ID"
            printf '{"type":"system","subtype":"task_started","task_id":"bshell001","tool_use_id":"toolu_shell_1","description":"Find recently active ledgers","task_type":"local_bash","session_id":"%s"}\n' "$SESSION_ID"
            printf '{"type":"system","subtype":"task_notification","task_id":"bshell001","tool_use_id":"toolu_shell_1","status":"completed","summary":"Find recently active ledgers","session_id":"%s"}\n' "$SESSION_ID"
            printf '{"type":"tool_progress","tool_name":"Bash","heartbeat":true,"elapsed_time_seconds":30,"parent_tool_use_id":"toolu_never_seen","tool_use_id":"toolu_never_seen-heartbeat-0","session_id":"%s"}\n' "$SESSION_ID"
            ;;
        *spawn-two-children*)
            # Two background sub-agents, in the records Claude Code 2.1.296
            # emits for them under --forward-subagent-text (captured on
            # 17 October 2026, the
            # concurrent-siblings case): the owner's two Agent calls, a
            # task_started each, the launch results, each child's own line
            # marked with its agent_id, and each child settling.
            printf '{"type":"assistant","session_id":"%s","parent_tool_use_id":null,"message":{"role":"assistant","content":[{"type":"text","text":"launching two"},{"type":"tool_use","id":"toolu_sib_a","name":"Agent","input":{"description":"sib-a","prompt":"Reply with exactly: child sib-a done","run_in_background":true}},{"type":"tool_use","id":"toolu_sib_b","name":"Agent","input":{"description":"sib-b","prompt":"Reply with exactly: child sib-b done","run_in_background":true}}]}}\n' "$SESSION_ID"
            for c in a b; do
                printf '{"type":"system","subtype":"task_started","task_id":"agent-sib-%s","tool_use_id":"toolu_sib_%s","description":"sib-%s","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","prompt":"Reply with exactly: child sib-%s done","session_id":"%s"}\n' "$c" "$c" "$c" "$c" "$SESSION_ID"
            done
            for c in a b; do
                printf '{"type":"user","session_id":"%s","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_sib_%s","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"tool_use_result":{"status":"async_launched","agentId":"agent-sib-%s","isAsync":true}}\n' "$SESSION_ID" "$c" "$c"
            done
            for c in a b; do
                printf '{"type":"assistant","session_id":"%s","parent_tool_use_id":"toolu_sib_%s","agent_id":"agent-sib-%s","subagent_type":"general-purpose","message":{"role":"assistant","content":[{"type":"text","text":"words only child sib-%s wrote"}]}}\n' "$SESSION_ID" "$c" "$c" "$c"
                printf '{"type":"system","subtype":"task_updated","task_id":"agent-sib-%s","patch":{"status":"completed","end_time":1},"session_id":"%s"}\n' "$c" "$SESSION_ID"
                printf '{"type":"system","subtype":"task_notification","task_id":"agent-sib-%s","tool_use_id":"toolu_sib_%s","status":"completed","summary":"words only child sib-%s wrote","session_id":"%s"}\n' "$c" "$c" "$c" "$SESSION_ID"
            done
            printf '{"type":"system","subtype":"background_tasks_changed","tasks":[],"session_id":"%s"}\n' "$SESSION_ID"
            ;;
        *child-reads-an-image*)
            # One background sub-agent that reads an image, in the spawn-two-children
            # shapes. Its forwarded line carries the image only as a content
            # block inside the tool_result, as Claude Code was measured
            # writing it (14 November 2026).
            printf '{"type":"assistant","session_id":"%s","parent_tool_use_id":null,"message":{"role":"assistant","content":[{"type":"text","text":"launching an image reader"},{"type":"tool_use","id":"toolu_img_child","name":"Agent","input":{"description":"img-reader","prompt":"Read dot.png","run_in_background":true}}]}}\n' "$SESSION_ID"
            printf '{"type":"system","subtype":"task_started","task_id":"agent-img-reader","tool_use_id":"toolu_img_child","description":"img-reader","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","prompt":"Read dot.png","session_id":"%s"}\n' "$SESSION_ID"
            printf '{"type":"user","session_id":"%s","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_img_child","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"tool_use_result":{"status":"async_launched","agentId":"agent-img-reader","isAsync":true}}\n' "$SESSION_ID"
            printf '{"type":"user","session_id":"%s","parent_tool_use_id":"toolu_img_child","agent_id":"agent-img-reader","subagent_type":"general-purpose","message":{"role":"user","content":[{"tool_use_id":"toolu_img_read_child","type":"tool_result","content":[{"type":"image","source":{"type":"base64","data":"%s","media_type":"image/png"}},{"type":"text","text":"words beside the child image"}]}]}}\n' "$SESSION_ID" "$DOT_PNG"
            printf '{"type":"system","subtype":"task_updated","task_id":"agent-img-reader","patch":{"status":"completed","end_time":1},"session_id":"%s"}\n' "$SESSION_ID"
            printf '{"type":"system","subtype":"task_notification","task_id":"agent-img-reader","tool_use_id":"toolu_img_child","status":"completed","summary":"read the image","session_id":"%s"}\n' "$SESSION_ID"
            printf '{"type":"system","subtype":"background_tasks_changed","tasks":[],"session_id":"%s"}\n' "$SESSION_ID"
            ;;
        *read-an-image*)
            # The resident's own image Read, as measured: the image in the
            # tool_result's content and again in a top-level
            # tool_use_result.file.base64.
            printf '{"type":"user","session_id":"%s","parent_tool_use_id":null,"message":{"role":"user","content":[{"tool_use_id":"toolu_img_read","type":"tool_result","content":[{"type":"image","source":{"type":"base64","data":"%s","media_type":"image/png"}},{"type":"text","text":"words beside the image"}]}]},"tool_use_result":{"type":"image","file":{"base64":"%s","type":"image/png","originalSize":75,"dimensions":{"originalWidth":8,"originalHeight":8,"displayWidth":8,"displayHeight":8}}}}\n' "$SESSION_ID" "$DOT_PNG" "$DOT_PNG"
            ;;
        'found '*)
            # `found <uuid|-> <pidfile>`: a Claude Code the resident started
            # with a shell command, as the control plane's found-process scan
            # sees one. `argv[0]` carries a `claude-code/` path segment, which
            # is what the classifier matches, and `--session-id` names the
            # conversation (none for `-`). Started from here so it is a
            # descendant of the unit's leader and its working directory is the
            # resident's, and its pid goes to `<pidfile>` for the story to kill.
            #
            # `; :` keeps bash from exec'ing `sleep` in its place, so the
            # process holding that argv stays the one the pid names. The sleep
            # bounds it whatever the story does, and its streams are detached
            # so it never holds the shim's pipes open.
            local found_args found_uuid found_pidfile
            read -r -a found_args <<< "${text#found }"
            found_uuid="${found_args[0]}"
            found_pidfile="${found_args[1]}"
            if [ "$found_uuid" = "-" ]; then
                exec -a /x/claude-code/2.1.226 bash -c 'sleep 300; :' x \
                    </dev/null >/dev/null 2>&1 &
            else
                exec -a /x/claude-code/2.1.226 bash -c 'sleep 300; :' x --session-id "$found_uuid" \
                    </dev/null >/dev/null 2>&1 &
            fi
            printf '%s\n' "$!" > "$found_pidfile.tmp" && mv "$found_pidfile.tmp" "$found_pidfile"
            ;;
        *inject-a-skill*)
            # A `user`-typed record with no `tunel_origin` marker — the exact
            # shape the real harness produces when it consults a skill mid-turn:
            # the skill's body lands in its own conversation as though someone
            # had typed and sent it. Only the control plane's own `deliver_chat`
            # writes the marker, so a record like this one, which never passed
            # through that path, has to read as the harness's own context
            # rather than as the operator's words.
            printf '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"name: some-skill\\nuse when..."}]}}\n'
            ;;
    esac
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"echo: %s"}]}}\n' "$text"
    # A `result` ends every turn, because the real harness emits one after
    # every turn — measured on Claude Code 2.1.251, four turns and four
    # results, including a compaction's own.
    #
    # Not cosmetic. The shim clears its "a turn is running" flag on exactly this
    # record, so a fixture that never emits one leaves every session looking
    # permanently busy — and a compact asked for on it is answered `busy`
    # forever, which reads as a product defect rather than a missing line in a
    # stand-in.
    printf '{"type":"result","subtype":"success","result":"echo: %s","duration_ms":12}\n' "$text"
}

while IFS= read -r line; do
    handle_line "$line"
done

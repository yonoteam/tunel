#!/usr/bin/env bash
# Stand-in for `codex app-server` in the shim's own tests: newline-delimited
# JSON-RPC on stdio, answering the two requests a handshake makes and nothing
# else. The walkthrough's fixture (`pwa/test/walkthrough/fixtures/fake-codex.mjs`)
# is the thorough one, reproducing the awkward parts of the real server; this is
# the smallest thing that can prove a shim became a Codex session, and it is
# shell rather than node so a Rust test does not need an interpreter to be
# installed to run.
#
# It also answers `thread/compact/start` and emits a `thread/tokenUsage/updated`
# notification, both unconditionally rather than behind a trigger, because
# nothing here models turns at all — the existing tests read their messages
# tolerantly (a bounded `take`, or a loop that pushes anything unexpected onto
# a `seen` list rather than failing on it), so an extra message costs nothing.
#
# Both shapes are an **assumption**, not a measurement: the probe that would
# have observed them got 401s on every call
# (30 August 2026). What is
# measured, from a different probe, is the one thing the shim actually keys
# on: a compaction's own item carries `"type":"contextCompaction"`
# (30 August 2026). The
# `tokenUsage` field names come from this build's own generated TypeScript,
# which is evidence about types and not about behaviour.
set -euo pipefail

# Refuses to be anything but an app-server. The shim spawns this binary with
# `app-server` as its first argument; every other harness spawns it with flags
# of its own. Exiting here is what makes a dispatch that picked the wrong
# harness fail immediately and visibly, rather than hanging in a handshake the
# other side is never going to start.
if [ "${1:-}" != "app-server" ]; then
  echo "fake-codex: spawned as something other than an app-server: $*" >&2
  exit 64
fi

# The id is the first key of every request this client sends, because
# serde_json orders an object's keys and "id" sorts before "method". Anchoring
# on that is what keeps this from picking up an id-shaped field further along
# the line.
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9][0-9]*\).*/\1/p'; }

while IFS= read -r line; do
  case "$line" in
    *'"id":100'*)
      # The client has answered the question below — with a decision, or with
      # an error because it had no way to ask anybody. Either way the exchange
      # this fixture stages is over, so it closes its stdout: a test waiting
      # for a message that is never coming ends rather than hanging.
      exit 0
      ;;
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"fake-codex/0"}}\n' "$(id_of "$line")"
      # Measured against the real server: the reply comes first and unsolicited
      # notifications follow it. A client that reads the next line as its reply
      # is wrong from the first exchange, and this fixture makes that wrongness
      # happen rather than papering over it.
      printf '%s\n' '{"method":"configWarning","params":{"summary":"a fake server"},"emittedAtMs":1}'
      ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"t-fake-thread","sessionId":"t-fake-thread"}}}\n' "$(id_of "$line")"
      # And then a question, unconditionally: a server request is the only
      # thing that shows whether the client can put one to a person, and a
      # client with no approvals handler answers it with an error instead. The
      # id is well clear of the client's own, which start at one — this
      # protocol numbers each direction separately.
      printf '%s\n' '{"id":100,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-fake-thread","turnId":"turn-1","itemId":"i1","startedAtMs":1,"command":"rm -rf build","cwd":"/srv/p","reason":"outside the workspace"}}'
      # `total` (cumulative across the thread) and `last` (this "turn"'s own)
      # are deliberately different numbers, so a test can tell the client is
      # reading `last` and not `total`. Assumption, not measured — see the
      # header.
      if [ "${FAKE_CODEX_NO_CONTEXT_WINDOW:-}" = "1" ]; then
        window='null'
      else
        window="${FAKE_CODEX_CONTEXT_WINDOW:-272000}"
      fi
      printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"t-fake-thread","turnId":"turn-1","tokenUsage":{"total":{"totalTokens":%s},"last":{"totalTokens":%s},"modelContextWindow":%s}}}\n' \
        "${FAKE_CODEX_TOKEN_TOTAL:-50000}" "${FAKE_CODEX_TOKEN_LAST:-8000}" "$window"
      ;;
    *'"method":"thread/compact/start"'*)
      printf '{"id":%s,"result":{}}\n' "$(id_of "$line")"
      # A compaction run as a turn. The `contextCompaction` item type is the
      # one measured fact this reproduces — the shim's discriminator for "this
      # turn is a compaction, not the operator's" — everything else here is an
      # assumption; see the header.
      printf '%s\n' '{"method":"turn/started","params":{"threadId":"t-fake-thread","turn":{"id":"turn-compact-1","items":[],"itemsView":"full","status":"inProgress","error":null,"startedAt":1,"completedAt":null,"durationMs":null}}}'
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"t-fake-thread","turnId":"turn-compact-1","completedAtMs":1,"item":{"type":"contextCompaction","id":"item-compact-1"}}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"t-fake-thread","turn":{"id":"turn-compact-1","items":[],"itemsView":"full","status":"completed","error":null,"startedAt":null,"completedAt":2,"durationMs":1}}}'
      ;;
  esac
done

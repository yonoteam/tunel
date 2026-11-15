# Trace records on Claude Code 2.1.304 and codex-cli 0.163.0

`trace-records.jsonl` holds one line per record shape, each the **body the
shim stores in the trace** (what `toTraceItems` is handed), not the harness's
wire line, with a `"_shape"` key naming it first. A test loader strips
`_shape` before use.

- Claude lines are stored whole, so they are the harness's own lines.
- Codex `item/started`/`item/completed` lines are the notification's `params`;
  every other Codex line is `{method, params}`. The Codex lines marked
  "stored" below were taken from what the real shim (`codex::session`) traced
  when the captured session was replayed through it, so their key order is
  serde's.

Captured 20 October 2026 (cheap models: Claude `haiku`, Codex `gpt-6-luna`),
redacted with `subagent-capture.mjs`'s `redact()` (installation, host and
organisation ids included, as `[redacted:<hash>]`); the raw captures are not shipped.

| `_shape` | source |
| --- | --- |
| `claude system/thinking_tokens`, `claude assistant empty thinking`, `claude rate_limit_event allowed_warning`, `claude system/init` | a 2.1.304 trace-record capture |
| `claude rate_limit_event allowed` | **Claude Code 2.1.296**, 19 October: the account stayed above its warning threshold all day on the 20th, so 2.1.304 sent only `allowed_warning` |
| `codex reasoning item/started`, `codex reasoning item/completed` | a 0.163.0 sub-agent capture, the owner thread's own reasoning item (no trace-record run produced one) |
| `codex reasoning with summary text` | **edited**: the completed item above with one `summary` entry added. No run produced reasoning text, including one asking for `summary: "detailed"` at medium effort. The entry is a plain string because the JSON schema generated from the installed 0.163.0 app-server (`ReasoningThreadItem`) types `summary` as an array of strings; the words in it are made up |
| `codex thread/readState/changed owner`, `account/updated`, `account/rateLimits/updated`, `remoteControl/status/changed`, `agentMessage table`, `thread/started`, `thread/settings/updated` | stored by the real shim from a 0.163.0 trace-record capture |
| `codex thread/readState/changed child` | **edited**: the owner line from a trace-record capture with its `threadId` replaced by a child thread id from a *different* sub-agent session, so its `turnId` and `revision` belong to that other session's owner. It was never seen on a child thread in 18 sub-agent runs |

A started reasoning item is told from a completed one by its params:
`startedAtMs` on `item/started`, `completedAtMs` on `item/completed`, never
both (measured on 0.162.1 and 0.163.0).

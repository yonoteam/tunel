# What real harnesses send to a tunel-shaped MCP server

Each `<run>/requests.jsonl` is recorded, with paths and account details replaced, from a capture made on 19 October 2026: three fresh sessions of Claude Code 2.1.296
(`claude-r*`) and three of codex-cli 0.162.1 (`codex-r*`), each one real turn
against a stub server named `tunel`. `claude-2.1.304-r*` and
`codex-0.163.0-r*` are the same capture on 20 October 2026 (Claude Code
2.1.304, codex-cli 0.163.0); their stub
already named the argument `exchange_id`. Every line is
`{"line": "<what the harness wrote>"}`.

Read by `tests/harness_envelopes.rs`, which replays them through the real
`tunel-resident --mcp-bridge`. The stub declared `reply_message` with an
argument named `message_id` (the real tool takes `exchange_id`), so the
captured `reply_message` lines are evidence of the envelope only; the test
renames that argument and says so.

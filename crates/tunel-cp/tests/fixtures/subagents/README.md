# Sub-agent stdout fixtures

Unsuffixed files are cut from captures of 17 October 2026 (Claude Code 2.1.296 on
haiku, Codex CLI 0.162.1 on gpt-6-luna), one capture per case. Files suffixed
`-2.1.304` / `-0.163.0` are the same cases cut the same way (run `r1`) from captures of 20 October 2026. Every
set stays: stored records were written by the older versions.
Claude files are the harness's raw `stream-json` stdout. Codex files keep only
the app-server's notifications and requests: the capture's replies to its own
polling are not what a shim reads. Refresh them by re-capturing the same cases after a harness update.
Every Claude task's `output_file` sits under `/tmp/claude-1000/`, not the
capture machine's user id.

Files suffixed `-0.172.0` are seven sub-agent endings captured on 30 November
2026 (Codex CLI 0.172.0 on gpt-6-luna): `complete`, `parent-interrupt`,
`interrupt-agent`, `followup-completed`, `followup-interrupted`,
`followup-unloaded` and `evict`. They hold notifications only. Each working
directory reads `/work/<case>`, and installation and server ids read
`[redacted:<hash>]`. The final state each child's row reaches is pinned in
`ENDINGS_0_172` (`src/bin/harness/codex/session/tests/replay.rs`).

`codex/large-child.jsonl` (0.34 MB, ten lines) is cut from run `run4` of a
capture of 14 November 2026 (Codex CLI
0.163.0, a gpt-6-luna child editing files with 64,000-byte context lines). It keeps
only the owner's `thread/started`, the owner's four `subAgentActivity` lines
(started and completed, so the child ends Completed), and the child's first
`fileChange` start and completion (about 64 KB each), the `commandExecution`
start and completion whose output is 140,015 bytes, and the child's first
`turn/diff/updated`. Paths under the capture directory read `/work/run4`
and its Codex home `/home/op/.codex`; nothing else is changed.

`claude-transcript-subagents/` is the `subagents/` directory Claude Code
wrote beside the owner's transcript in the nested-grandchild case, cut to its
`user` and `assistant` records: what a pick-up backfill reads.

`claude/tool-progress-owner.jsonl` and `claude/tool-progress-child.jsonl` are
cut from runs `owner-r1` and `child-r1` of a
capture of 27 October 2026 (Claude Code 2.1.304 on
haiku): a long Bash call made by the owner, and one made inside a foreground
sub-agent. Both carry `tool_progress` heartbeats. `control_request` lines are
left out (and `rate_limit_event` from the owner file), and call ids, agent and
task ids, the session id and the working directory are replaced consistently
with readable names. Every path derived from the working directory follows it:
`memory_paths` names `/home/op/.claude/projects/-work-<run>/memory/` and a
task's `output_file` sits under `/tmp/claude-1000/-work-<run>/`, so neither
file carries the capture machine's home directory or user id.

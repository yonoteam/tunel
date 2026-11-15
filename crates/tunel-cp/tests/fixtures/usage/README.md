# Usage-limit answers

One JSON line each, in the shape a harness wrote. Personal values (plan type,
usage numbers, credits, skill and agent names) were replaced with neutral ones;
every record keeps its shape and field types.

- `claude-get-usage.json` — Claude Code 2.1.304's `control_response` to a
  `get_usage` control request sent before any turn. It pins the weekly and
  five-hour windows read from `rate_limits`. Its `request_id` is the probe's,
  `probe-usage-0`.
- `codex-rate-limits-prolite.json` — codex-cli 0.163.0's reply (`id` 2) to
  `account/rateLimits/read`. It pins the single-window shape: the weekly window
  in `primary`, `secondary` null, so there is no five-hour window.
- `codex-rate-limits-plus.json` — the `rateLimits` object of an
  `account/rateLimits/updated` notification, wrapped as the `id` 2 reply the
  read answers with (the read and the notification carry the same
  `RateLimitSnapshot` in 0.163.0's generated app-server schema). It pins the
  two-window shape: the 5-hour window is `primary` and the weekly one
  `secondary`, the reverse of the file above, which is why the windows are
  chosen by `windowDurationMins`.

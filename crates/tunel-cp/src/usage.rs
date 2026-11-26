//! Asking both harnesses how much of the account's usage limits is used.
//!
//! The phone's Settings screen shows a weekly ring and a 5-hour line per
//! harness. Neither number is anywhere tunel already holds: Claude Code's
//! streamed `rate_limit_event` carries a percentage only once a warning
//! threshold is crossed, and a Codex resident reports its limits only while it
//! is running a turn. So the control plane starts each harness itself, asks
//! the one question each answers before any turn — free, no model call — and
//! stops it. Measured on 20 October 2026:
//!
//! - **Claude Code** answers a `get_usage` control request on stdin with
//!   `response.rate_limits.seven_day` / `.five_hour`, each `{utilization
//!   0–100, resets_at ISO-8601}`.
//! - **Codex** answers `account/rateLimits/read` after `initialize` with
//!   `rateLimits.primary` / `.secondary`, each `{usedPercent,
//!   windowDurationMins, resetsAt (unix seconds)}`. **Which one is weekly is
//!   decided by its length, never its position**: the two swap between plans.
//!
//! ## The start is always the lean one
//!
//! Settings asks the question each time it opens, so the harness started to
//! answer it must run nothing else: opening a screen must not run any of the
//! operator's hooks or MCP servers.
//! Both argv lists below were measured to answer under exactly these flags.
//! A marker hook and a marker MCP server planted in a scratch copy of each
//! configuration did not run under these flags, and did run under a full
//! start. There is no fallback to a full start.
//!
//! - Claude: `--setting-sources ""` loads no settings file, so no hook, plugin
//!   or status line; `--strict-mcp-config` with no `--mcp-config` loads no MCP
//!   server from anywhere.
//! - Codex: `-c mcp_servers={}` was measured **not** to remove a configured
//!   server (the override merges), so every server the operator's
//!   `config.toml` names is turned off by name. A name the override syntax
//!   cannot address (a dotted one was measured to stop Codex starting at all)
//!   is a server that cannot be turned off, so Codex is then not asked. Hooks,
//!   plugins (which can carry servers of their own) and apps are turned off as
//!   features.
//! - Each runs in a folder made for that one check inside the dedicated
//!   `usage-probe/` parent, owner-only and empty when it starts, and removed
//!   once its process group is gone. An empty folder holds no project
//!   configuration for either harness to load, and a fresh folder per check
//!   means files left by one check never reach a later one.
//!
//! ## Stopping one
//!
//! Starting, the folder, stopping and the one-at-a-time cache are implemented
//! in `harness_probe` and shared with the launch picker's Codex model list.
//! This section states what they do for this check.
//!
//! Each harness runs in a process group of its own and the whole group is
//! killed — on an answer, on a refusal, and at [`DEADLINE_MS`] — so a child it
//! forked does not outlive it. The two are asked concurrently, on threads of
//! their own; the daemon runs the whole check on a thread of its own as well,
//! so it can never delay a stop.
//!
//! ## Asking again
//!
//! [`check_all`] answers from a reading younger than [`CACHE_MS`] rather than
//! starting harnesses again, and runs at most one check at a time: a caller
//! that arrives while one is running waits for it and shares its answer. So
//! repeated opens of Settings cannot pile up processes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::harness_probe::{self, converse, in_fresh_folder, prepare_parent, send, ProbeFailure};

pub use proto::payload::{HarnessLimits, UsageLimits, Window};

/// Age below which a reading is reused instead of starting the harnesses again.
pub const CACHE_MS: i64 = 30_000;

/// The environment variable a debug build reads a shorter cache lifetime
/// from, in milliseconds. Test-only, like the other `TUNEL_TEST_*` switches:
/// a release build never reads it, so the shipped lifetime is [`CACHE_MS`]
/// whatever the environment says. The walkthrough uses it to prove that
/// "Check again" starts the harnesses again without waiting out [`CACHE_MS`].
pub const TEST_ONLY_CACHE_MS_ENV: &str = "TUNEL_TEST_USAGE_CACHE_MS";

/// The cache lifetime a control plane uses: [`CACHE_MS`], unless this is a
/// debug build and `raw` (the value of [`TEST_ONLY_CACHE_MS_ENV`]) is a
/// non-negative whole number of milliseconds. The build is a parameter, so a
/// test in either build can check both results.
pub fn cache_ms_for(debug_build: bool, raw: Option<&str>) -> i64 {
    if !debug_build {
        return CACHE_MS;
    }
    raw.and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|ms| *ms >= 0)
        .unwrap_or(CACHE_MS)
}

/// How long one harness is given to answer, from its start.
///
/// Both answered in about a second when measured (988 ms and 1118 ms, the
/// whole start included). Ten times that leaves room for a cold disk cache or
/// a slow network round trip to the account service. The harnesses run
/// concurrently, so a check that reaches this limit ends about [`DEADLINE_MS`]
/// after it starts. The phone stops waiting after `usageAnswerTimeoutMs`
/// (default 20 000 ms, in `pwa/src/conn.ts`). That the check ends inside that
/// wait is an expectation from the two constants, not a measurement.
pub const DEADLINE_MS: i64 = 10_000;

/// The longest harness sentence carried into an error, in characters.
const MAX_REASON_CHARS: usize = 200;

/// Window lengths in minutes, as Codex reports `windowDurationMins`.
const WEEK_MINS: u64 = 10_080;
const FIVE_HOURS_MINS: u64 = 300;

/// The id the Claude `get_usage` request carries, matched on the answer.
const CLAUDE_REQUEST_ID: &str = "tunel-usage-0";

/// The lean Claude Code start, measured (see the module doc). The harness-compat
/// usage probe reads this list out of this file, so the measurement and the
/// code cannot drift.
pub const CLAUDE_USAGE_ARGV: [&str; 11] = [
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--permission-prompt-tool",
    "stdio",
    "--setting-sources",
    "",
    "--strict-mcp-config",
];

/// The lean Codex start before the per-server overrides
/// ([`UsageProbeConfig::codex_argv`] appends one per configured MCP server).
/// Read by the same probe.
pub const CODEX_USAGE_ARGV: [&str; 7] = [
    "app-server",
    "--disable",
    "hooks",
    "--disable",
    "plugins",
    "--disable",
    "apps",
];

/// The running check, if any, and the last reading. Defined in `harness_probe`.
pub type Flight = harness_probe::Flight<UsageLimits>;

/// Where and how the harnesses are started.
#[derive(Clone)]
pub struct UsageProbeConfig {
    pub claude_bin: String,
    pub codex_bin: String,
    /// The dedicated parent of the folders the harnesses run in — one made
    /// fresh per harness per check, and removed after it.
    pub dir: PathBuf,
    /// Where Codex reads `config.toml` from — the directory the harness itself
    /// will read, so the servers named here are the ones it would start.
    pub codex_home: PathBuf,
    pub deadline_ms: i64,
    /// How long a reading is answered from: [`CACHE_MS`], or a debug build's
    /// test override (see [`cache_ms_for`]).
    pub cache_ms: i64,
    /// Shared by every clone, so all callers share one cache and one running
    /// check.
    pub flight: Arc<Flight>,
}

impl UsageProbeConfig {
    pub fn new(claude_bin: String, codex_bin: String, dir: PathBuf, codex_home: PathBuf) -> Self {
        Self {
            claude_bin,
            codex_bin,
            dir,
            codex_home,
            deadline_ms: DEADLINE_MS,
            cache_ms: CACHE_MS,
            flight: Arc::default(),
        }
    }

    /// The control plane's own: its configured binaries, `usage-probe/` beside
    /// the registry in its state directory, and the Codex home the harness
    /// will read — `CODEX_HOME` when this process has one, since the harness
    /// inherits this environment, and `~/.codex` otherwise.
    pub fn for_control_plane(cfg: &crate::daemon::CpConfig, home: &Path) -> Self {
        let codex_home = codex_home_from(std::env::var_os("CODEX_HOME"), home);
        let mut probe = Self::new(
            cfg.claude_bin.clone(),
            cfg.codex_bin.clone(),
            cfg.registry_path.with_file_name("usage-probe"),
            codex_home,
        );
        probe.cache_ms = cache_ms_for(
            cfg!(debug_assertions),
            std::env::var(TEST_ONLY_CACHE_MS_ENV).ok().as_deref(),
        );
        probe
    }

    pub fn claude_argv(&self) -> Vec<String> {
        CLAUDE_USAGE_ARGV.map(String::from).to_vec()
    }

    /// The lean Codex argv, with every MCP server the operator's config names
    /// turned off by name — or the sentence saying why Codex will not be
    /// started, when one of them cannot be.
    pub fn codex_argv(&self) -> Result<Vec<String>, String> {
        let mut argv = CODEX_USAGE_ARGV.map(String::from).to_vec();
        argv.extend(mcp_off_args(&self.codex_home.join("config.toml"), None)?);
        Ok(argv)
    }
}

/// The lean start for a Codex session: no hooks, plugins or apps. These are
/// `-c` overrides rather than `--disable`, because Codex refuses an unknown
/// name given to `--disable` at spawn, which would stop every session if a
/// later Codex renamed a feature, while an unknown `features.*` key is
/// accepted silently. (The limits check keeps its own `--disable` argv.)
pub const LEAN_FEATURE_OVERRIDES: [&str; 6] = [
    "-c",
    "features.hooks=false",
    "-c",
    "features.plugins=false",
    "-c",
    "features.apps=false",
];

/// The Codex home a harness started from this process reads: `CODEX_HOME`
/// when it is absolute, else `<home>/.codex`.
pub fn codex_home_from(env: Option<std::ffi::OsString>, home: &Path) -> PathBuf {
    env.map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".codex"))
}

/// One `-c mcp_servers.<name>.enabled=false` pair for every MCP server the
/// config at `path` names, except `keep`, or why one of them cannot be turned
/// off (see [`configured_mcp_servers`]).
pub fn mcp_off_args(path: &Path, keep: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    for name in configured_mcp_servers(path)? {
        if Some(name.as_str()) == keep {
            continue;
        }
        args.push("-c".into());
        args.push(format!("mcp_servers.{name}.enabled=false"));
    }
    Ok(args)
}

/// The MCP server names in a Codex `config.toml`, sorted, or why one of them
/// cannot be turned off from the command line.
///
/// A file that is absent names none. One that cannot be read or parsed is
/// refused rather than read as naming none: Codex reads the same file, and a
/// server missing from this list is one Codex would start.
fn configured_mcp_servers(path: &Path) -> Result<Vec<String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "the Codex config could not be read");
            return Err(CODEX_CONFIG_UNREADABLE.into());
        }
    };
    let table: toml::Table = toml::from_str(&text).map_err(|e| {
        tracing::warn!(path = %path.display(), error = %e, "the Codex config could not be parsed");
        CODEX_CONFIG_UNREADABLE.to_string()
    })?;
    let Some(servers) = table.get("mcp_servers") else {
        return Ok(Vec::new());
    };
    let Some(servers) = servers.as_table() else {
        return Err(CODEX_CONFIG_UNREADABLE.into());
    };
    let mut names: Vec<String> = servers.keys().cloned().collect();
    names.sort();
    if let Some(bad) = names.iter().find(|n| !addressable(n)) {
        tracing::warn!(
            server = %bad,
            "a Codex MCP server's name cannot be addressed by a -c override, so Codex is not asked for its limits"
        );
        return Err(CODEX_SERVER_CANNOT_BE_TURNED_OFF.into());
    }
    Ok(names)
}

/// Whether a name can sit between two dots of a `-c` key path. Measured: a
/// dotted name, quoted or not, makes Codex refuse to start.
fn addressable(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

// ------------------------------------------------------------ the sentences

/// The sentences below are every error the operator can read about a harness
/// that gave no number. The phone displays them unchanged.
const CODEX_CONFIG_UNREADABLE: &str = "Codex wasn't checked: its config file couldn't be read.";
const CODEX_SERVER_CANNOT_BE_TURNED_OFF: &str =
    "Codex wasn't checked: an MCP server in its config can't be turned off for the check.";

fn not_installed(name: &str) -> String {
    format!("{name} isn't installed.")
}

fn could_not_start(name: &str) -> String {
    format!("{name} couldn't be started.")
}

fn did_not_answer(name: &str) -> String {
    format!("{name} didn't answer.")
}

fn no_weekly_limit(name: &str) -> String {
    format!("{name} doesn't report a weekly limit for this account.")
}

fn refused(name: &str, said: &str) -> String {
    let said: String = said.trim().chars().take(MAX_REASON_CHARS).collect();
    if said.is_empty() {
        format!("{name} couldn't report its limits.")
    } else {
        format!("{name} couldn't report its limits: {said}")
    }
}

const CLAUDE: &str = "Claude Code";
const CODEX: &str = "Codex";

fn failed(error: String) -> HarnessLimits {
    HarnessLimits {
        weekly: None,
        five_hour: None,
        error: Some(error),
        checked_at_ms: 0,
    }
}

/// A reading with its windows, carrying an error sentence when the weekly
/// window is missing. The caller sets `checked_at_ms`.
fn reading(name: &str, weekly: Option<Window>, five_hour: Option<Window>) -> HarnessLimits {
    HarnessLimits {
        error: weekly.is_none().then(|| no_weekly_limit(name)),
        weekly,
        five_hour,
        checked_at_ms: 0,
    }
}

// ------------------------------------------------------------ the parsers

/// A percentage as a harness reported it: rounded to whole percent, never
/// below zero. `None` for anything that is not a number.
fn percent(v: &Value) -> Option<u32> {
    let n = v.as_f64()?;
    if !n.is_finite() {
        return None;
    }
    Some(n.max(0.0).round().min(f64::from(u32::MAX)) as u32)
}

/// Claude Code's answer to `get_usage` — the whole `control_response` line.
pub fn parse_claude_usage(v: &Value) -> HarnessLimits {
    let response = &v["response"];
    if response["subtype"] == "error" {
        return failed(refused(
            CLAUDE,
            response["error"].as_str().unwrap_or_default(),
        ));
    }
    let limits = &response["response"]["rate_limits"];
    let window = |w: &Value| -> Option<Window> {
        Some(Window {
            pct: percent(&w["utilization"])?,
            resets_at_ms: parse_rfc3339_ms(w["resets_at"].as_str()?)?,
        })
    };
    reading(
        CLAUDE,
        window(&limits["seven_day"]),
        window(&limits["five_hour"]),
    )
}

/// Codex's reply to `account/rateLimits/read` — the whole JSON-RPC line.
///
/// The weekly window is the one whose `windowDurationMins` is a week and the
/// 5-hour one the one that is five hours, wherever each sits.
pub fn parse_codex_rate_limits(v: &Value) -> HarnessLimits {
    if let Some(err) = v.get("error") {
        return failed(refused(CODEX, err["message"].as_str().unwrap_or_default()));
    }
    let limits = &v["result"]["rateLimits"];
    let windows: Vec<(u64, Window)> = ["primary", "secondary"]
        .iter()
        .filter_map(|slot| {
            let w = &limits[slot];
            Some((
                w["windowDurationMins"].as_u64()?,
                Window {
                    pct: percent(&w["usedPercent"])?,
                    resets_at_ms: w["resetsAt"].as_i64()?.checked_mul(1000)?,
                },
            ))
        })
        .collect();
    let of_length = |mins: u64| windows.iter().find(|(m, _)| *m == mins).map(|(_, w)| *w);
    reading(CODEX, of_length(WEEK_MINS), of_length(FIVE_HOURS_MINS))
}

/// An RFC 3339 timestamp — `2026-10-21T16:59:59.556326+00:00` — in unix
/// milliseconds, the fraction truncated. `None` for anything else.
fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut i = 19;
    let mut millis = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let digits = &s[start..i];
        if digits.is_empty() {
            return None;
        }
        let ms: String = digits.chars().chain("00".chars()).take(3).collect();
        millis = ms.parse().ok()?;
    }
    let offset_secs = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let secs = num(i + 1, 2)? * 3600 + num(i + 4, 2)? * 60;
            if *sign == b'+' {
                secs
            } else {
                -secs
            }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    Some(secs * 1000 + millis)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ------------------------------------------------------------ the check

/// Both harnesses' readings: from a reading younger than `cfg.cache_ms` if
/// there is one, from the check already running if there is one, and
/// otherwise from a new check, which this caller runs.
///
/// `now` is the clock in unix milliseconds. It decides the cache's age, each
/// harness's deadline and the time a reading is stamped with, and is a
/// parameter so a test can move it past a deadline instead of sleeping one out.
pub fn check_all(cfg: &UsageProbeConfig, now: impl Fn() -> i64 + Sync) -> UsageLimits {
    harness_probe::once_cached(&cfg.flight, cfg.cache_ms, &now, || ask_both(cfg, &now))
}

fn unanswered(name: &str, why: ProbeFailure) -> HarnessLimits {
    failed(match why {
        ProbeFailure::NotInstalled => not_installed(name),
        ProbeFailure::CouldNotStart => could_not_start(name),
        ProbeFailure::DidNotAnswer => did_not_answer(name),
    })
}

fn ask_both(cfg: &UsageProbeConfig, now: &(impl Fn() -> i64 + Sync)) -> UsageLimits {
    let parent = prepare_parent(&cfg.dir);
    std::thread::scope(|scope| {
        let claude = scope.spawn(|| {
            in_fresh_folder(
                &parent,
                "claude",
                || failed(could_not_start(CLAUDE)),
                |dir| ask_claude(cfg, dir, now),
            )
        });
        let codex = scope.spawn(|| match cfg.codex_argv() {
            Err(why) => failed(why),
            Ok(argv) => in_fresh_folder(
                &parent,
                "codex",
                || failed(could_not_start(CODEX)),
                |dir| ask_codex(cfg, &argv, dir, now),
            ),
        });
        let stamp = |h: std::thread::Result<HarnessLimits>, name: &str| {
            let mut h = h.unwrap_or_else(|_| failed(did_not_answer(name)));
            h.checked_at_ms = now();
            h
        };
        UsageLimits {
            claude_code: stamp(claude.join(), CLAUDE),
            codex: stamp(codex.join(), CODEX),
        }
    })
}

fn ask_claude(cfg: &UsageProbeConfig, dir: &Path, now: &impl Fn() -> i64) -> HarnessLimits {
    let request = serde_json::json!({
        "type": "control_request",
        "request_id": CLAUDE_REQUEST_ID,
        "request": {"subtype": "get_usage"},
    });
    converse(
        CLAUDE,
        &cfg.claude_bin,
        &cfg.claude_argv(),
        dir,
        cfg.deadline_ms,
        now,
        &[request],
        |why| unanswered(CLAUDE, why),
        |line, _stdin| {
            (line["type"] == "control_response"
                && line["response"]["request_id"] == CLAUDE_REQUEST_ID)
                .then(|| parse_claude_usage(line))
        },
    )
}

/// The `initialize` request Codex's app-server requires before any other,
/// naming the client `tunel`. Request id 1.
pub(crate) fn codex_initialize() -> Value {
    serde_json::json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "tunel", "title": null, "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"requestAttestation": false},
        },
    })
}

fn ask_codex(
    cfg: &UsageProbeConfig,
    argv: &[String],
    dir: &Path,
    now: &impl Fn() -> i64,
) -> HarnessLimits {
    converse(
        CODEX,
        &cfg.codex_bin,
        argv,
        dir,
        cfg.deadline_ms,
        now,
        &[codex_initialize()],
        |why| unanswered(CODEX, why),
        // A line carrying `method` is a request or notification from the
        // server, numbered independently of ours, so only replies are
        // matched by id.
        |line, stdin| match line.get("method").map_or(line["id"].as_u64(), |_| None) {
            Some(1) if line.get("error").is_some() => Some(failed(refused(
                CODEX,
                line["error"]["message"].as_str().unwrap_or_default(),
            ))),
            Some(1) => {
                let next = [
                    serde_json::json!({"method": "initialized", "params": {}}),
                    serde_json::json!({"id": 2, "method": "account/rateLimits/read"}),
                ];
                for message in next {
                    if send(stdin, &message).is_err() {
                        return Some(failed(did_not_answer(CODEX)));
                    }
                }
                None
            }
            Some(2) => Some(parse_codex_rate_limits(line)),
            _ => None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_reset_times_read_with_an_offset_a_zulu_and_no_fraction() {
        assert_eq!(
            parse_rfc3339_ms("2026-10-21T16:59:59.556326+00:00"),
            Some(1_792_601_999_556)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-10-21T16:59:59Z"),
            Some(1_792_601_999_000)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-10-21T18:59:59.5+02:00"),
            Some(1_792_601_999_500)
        );
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T12:00:00-01:30"),
            Some(1_709_213_400_000)
        );
    }

    #[test]
    fn usage_reset_times_that_are_not_rfc3339_read_as_nothing() {
        for bad in [
            "",
            "tomorrow",
            "2026-10-21",
            "2026-10-21T16:59:59",
            "2026-13-21T16:59:59Z",
            "2026-10-21T16:59:59.Z",
            "2026-10-21T16:59:59+0000",
            "２026-10-21T16:59:59Z",
        ] {
            assert_eq!(parse_rfc3339_ms(bad), None, "{bad:?}");
        }
    }
}

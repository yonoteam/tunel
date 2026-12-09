//! Test usage parsing, process lifecycle and replies to the requesting device.
//! Shell harnesses record starts, argv and working directories separately
//! per fixture. Their answers use captured lines in `tests/fixtures/usage/`.
//! Run this request family with `cargo nextest run -p tunel-cp -E 'test(/usage/)'`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait, wait_past, PROCESS_START};
use tunel_cp::testing::{CollectedLink, CpBuilder};
use tunel_cp::usage::{
    cache_ms_for, check_all, error_sentence, parse_claude_usage, parse_codex_rate_limits,
    HarnessLimits, UsageProbeConfig, Window, CACHE_MS,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/usage")
        .join(name)
}

fn fixture_json(name: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(fixture(name)).unwrap()).unwrap()
}

/// The reset instant 2026-10-21T16:59:59.556326+00:00 in Unix milliseconds.
const CLAUDE_WEEK_RESETS_MS: i64 = 1_792_601_999_556;
/// The reset instant 2026-10-20T17:19:59.556305+00:00 in Unix milliseconds.
const CLAUDE_FIVE_HOUR_RESETS_MS: i64 = 1_792_516_799_556;

#[test]
fn usage_claude_answer_reads_as_weekly_70_and_five_hour_40_with_their_resets() {
    let got = parse_claude_usage(&fixture_json("claude-get-usage.json"));
    assert_eq!(got.error, None, "{got:?}");
    assert_eq!(
        got.weekly,
        Some(Window {
            pct: 70,
            resets_at_ms: CLAUDE_WEEK_RESETS_MS
        })
    );
    assert_eq!(
        got.five_hour,
        Some(Window {
            pct: 40,
            resets_at_ms: CLAUDE_FIVE_HOUR_RESETS_MS
        })
    );
}

#[test]
fn usage_codex_prolite_reads_its_primary_window_as_the_weekly_one_and_has_no_five_hour() {
    let got = parse_codex_rate_limits(&fixture_json("codex-rate-limits-prolite.json"));
    assert_eq!(got.error, None, "{got:?}");
    assert_eq!(
        got.weekly,
        Some(Window {
            pct: 4,
            resets_at_ms: 1_793_084_681_000
        })
    );
    assert_eq!(got.five_hour, None);
}

/// Choose window duration rather than position: the weekly window is
/// `secondary` on Plus and `primary` on Pro Lite.
#[test]
fn usage_codex_plus_chooses_windows_by_length_never_by_position() {
    let got = parse_codex_rate_limits(&fixture_json("codex-rate-limits-plus.json"));
    assert_eq!(got.error, None, "{got:?}");
    assert_eq!(
        got.weekly,
        Some(Window {
            pct: 31,
            resets_at_ms: 1_788_272_128_000
        })
    );
    assert_eq!(
        got.five_hour,
        Some(Window {
            pct: 11,
            resets_at_ms: 1_787_783_860_000
        })
    );
}

#[test]
fn usage_a_refusal_from_either_harness_is_an_error_and_no_window() {
    let claude = parse_claude_usage(&serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": "r", "error": "not supported"}
    }));
    // Preserve the harness error so failure is distinct from an account
    // without a weekly window.
    assert_eq!(
        claude.error.as_deref(),
        Some("Claude couldn't report its limits: not supported")
    );
    assert_eq!((claude.weekly, claude.five_hour), (None, None));
    let codex = parse_codex_rate_limits(&serde_json::json!({
        "id": 2,
        "error": {"code": -32600, "message": "codex account authentication required to read rate limits"}
    }));
    assert_eq!(
        codex.error.as_deref(),
        Some("Codex couldn't report its limits: codex account authentication required to read rate limits")
    );
    assert_eq!((codex.weekly, codex.five_hour), (None, None));
}

/// Without credentials Claude returned `success` with null `rate_limits`
/// in the 20 October 2026 probe. Missing limits must not be rendered as zero.
#[test]
fn usage_an_answer_with_no_weekly_window_says_so_rather_than_drawing_a_number() {
    let claude = parse_claude_usage(&serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": "r",
                     "response": {"rate_limits_available": false, "rate_limits": null}}
    }));
    assert_eq!(claude.weekly, None);
    assert_eq!(
        claude.error.as_deref(),
        Some(error_sentence::NO_WEEKLY_LIMIT)
    );
}

/// Use `{BOUNDED_UNTIL} <condition>; do tick; done` for fixture file waits.
/// Bound each loop independently of the check under test, because a failed
/// assertion can delete its awaited directory before process cleanup.
/// Five hundred ticks of 20 ms bound that failure to ten seconds.
const BOUNDED_UNTIL: &str =
    "n=0; tick() { n=$((n+1)); [ $n -lt 500 ] || exit 3; sleep 0.02; }; until";

/// Silent fixtures and their children are limited to one minute independently
/// of probe cleanup. This exceeds the tested deadlines while limiting leaks
/// after an assertion failure.
const SILENT_SECS: u32 = 60;

struct Fakes {
    dir: tempfile::TempDir,
}

impl Fakes {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The generated script records pid, cwd and each argv element before
    /// running the fake, so tests can count starts and inspect the exact launch
    /// context.
    fn write(&self, name: &str, body: &str) -> String {
        let path = self.path(name);
        let script = format!(
            "#!/bin/sh\n\
             d='{dir}'\n\
             {{ echo \"pid $$\"; echo \"cwd $(pwd)\"; echo \"held $(ls -A | wc -l)\"; \
             echo \"mode $(stat -c %a .)\"; for a in \"$@\"; do echo \"arg $a\"; done; }} \
             > \"$d/{name}.spawn.$$\"\n\
             echo $$ >> \"$d/{name}.spawns\"\n\
             {body}\n",
            dir = self.dir.path().display(),
        );
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    fn spawns(&self, name: &str) -> usize {
        std::fs::read_to_string(self.path(&format!("{name}.spawns")))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn recorded(&self, name: &str) -> (String, Vec<String>, String, String) {
        let entry = std::fs::read_dir(self.dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{name}.spawn."))
            })
            .unwrap_or_else(|| panic!("{name} was never spawned"));
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let mut cwd = String::new();
        let mut argv = Vec::new();
        let (mut held, mut mode) = (String::new(), String::new());
        for line in text.lines() {
            if let Some(h) = line.strip_prefix("held ") {
                held = h.trim().to_string();
            } else if let Some(m) = line.strip_prefix("mode ") {
                mode = m.trim().to_string();
            } else if let Some(c) = line.strip_prefix("cwd ") {
                cwd = c.to_string();
            } else if let Some(a) = line.strip_prefix("arg ") {
                argv.push(a.to_string());
            } else if line == "arg" {
                argv.push(String::new());
            }
        }
        (cwd, argv, held, mode)
    }

    /// Echo the actual `get_usage` request id in the captured Claude response
    /// after executing the test's `before` script.
    fn claude(&self, before: &str) -> String {
        self.write(
            "claude",
            &format!(
                "{before}\n\
                 IFS= read -r line\n\
                 id=$(printf '%s' \"$line\" | sed -n 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/p')\n\
                 sed \"s/probe-usage-0/$id/\" '{fixture}'\n\
                 exec cat >/dev/null",
                fixture = fixture("claude-get-usage.json").display()
            ),
        )
    }

    /// Complete Codex initialization before returning the captured limits
    /// response, after executing the test's `before` script.
    fn codex(&self, before: &str, answer: &str) -> String {
        self.write(
            "codex",
            &format!(
                "{before}\n\
                 IFS= read -r line\n\
                 echo '{{\"id\":1,\"result\":{{}}}}'\n\
                 IFS= read -r line\n\
                 IFS= read -r line\n\
                 cat '{fixture}'\n\
                 exec cat >/dev/null",
                fixture = fixture(answer).display()
            ),
        )
    }

    fn config(&self, claude: String, codex: String) -> UsageProbeConfig {
        let home = self.path("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        UsageProbeConfig::new(claude, codex, self.path("usage-probe"), home)
    }
}

fn real_clock() -> i64 {
    now_ms() as i64
}

/// The helper treats an absent `/proc` entry or a zombie as terminated. A
/// zombie has no running code and needs only reaping.
fn gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

#[test]
fn usage_both_harnesses_answer_through_the_check() {
    let f = Fakes::new();
    let cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let got = check_all(&cfg, real_clock);
    assert_eq!(got.claude_code.weekly.map(|w| w.pct), Some(70), "{got:?}");
    assert_eq!(got.codex.weekly.map(|w| w.pct), Some(31), "{got:?}");
    assert!(got.claude_code.checked_at_ms > 0 && got.codex.checked_at_ms > 0);
}

#[test]
fn usage_a_harness_that_is_not_installed_says_so() {
    let f = Fakes::new();
    let cfg = f.config(
        f.path("no-such-claude").display().to_string(),
        f.path("no-such-codex").display().to_string(),
    );
    let got = check_all(&cfg, real_clock);
    for (name, h, said) in [
        ("claude", &got.claude_code, error_sentence::NOT_INSTALLED),
        ("codex", &got.codex, error_sentence::NOT_INSTALLED),
    ] {
        assert_eq!(h.error.as_deref(), Some(said), "{name}");
        assert_eq!((h.weekly, h.five_hour), (None, None), "{name}");
    }
}

#[test]
fn usage_an_unusable_executable_and_invalid_config_produce_no_readings_or_codex_start() {
    let f = Fakes::new();
    let cfg = f.config(
        f.dir.path().display().to_string(),
        f.codex("", "codex-rate-limits-prolite.json"),
    );
    std::fs::write(cfg.codex_home.join("config.toml"), "[invalid").unwrap();
    let got = check_all(&cfg, real_clock);
    assert_eq!(
        got.claude_code.error.as_deref(),
        Some(error_sentence::COULD_NOT_START)
    );
    assert_eq!(
        got.codex.error.as_deref(),
        Some(error_sentence::CONFIG_UNREADABLE)
    );
    for reading in [&got.claude_code, &got.codex] {
        assert_eq!((reading.weekly, reading.five_hour), (None, None));
        assert!(reading.checked_at_ms > 0);
    }
    assert_eq!(f.spawns("codex"), 0);
}

/// Advance the injected clock past the deadline only after the fixture
/// forks its child. Then verify termination of both parent and child,
/// without waiting for the real probe deadline.
#[test]
fn usage_a_harness_that_never_answers_is_abandoned_and_its_whole_group_killed() {
    let f = Fakes::new();
    let silent = format!(
        "sleep {SILENT_SECS} &\n\
         echo $! > '{d}/child.pid.tmp' && mv '{d}/child.pid.tmp' '{d}/child.pid'\n\
         echo $$ > '{d}/parent.pid.tmp' && mv '{d}/parent.pid.tmp' '{d}/parent.pid'\n\
         exec sleep {SILENT_SECS}",
        d = f.dir.path().display()
    );
    let claude = f.write("claude", &silent);
    let cfg = f.config(claude, f.codex("", "codex-rate-limits-prolite.json"));
    let parent_file = f.path("parent.pid");
    let clock = {
        let parent_file = parent_file.clone();
        move || {
            if parent_file.exists() {
                real_clock() + 3_600_000
            } else {
                real_clock()
            }
        }
    };
    let got = check_all(&cfg, clock);
    assert_eq!(
        got.claude_code.error.as_deref(),
        Some(error_sentence::DID_NOT_ANSWER)
    );
    assert_eq!(got.claude_code.weekly, None);
    let pid = |name: &str| -> i32 {
        std::fs::read_to_string(f.path(name))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let (parent, child) = (pid("parent.pid"), pid("child.pid"));
    wait(
        "the silent harness and the child it forked are both gone",
        || Ok((gone(parent) && gone(child)).then_some(())),
    );
}

#[test]
fn usage_two_checks_inside_the_cache_window_start_one_process_per_harness() {
    let f = Fakes::new();
    let cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-prolite.json"));
    let t0 = real_clock();
    let first = check_all(&cfg, || t0);
    let second = check_all(&cfg, || t0 + CACHE_MS - 1);
    assert_eq!(first, second);
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (1, 1));
    check_all(&cfg, || t0 + CACHE_MS + 1);
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (2, 2));
}

/// Only debug builds may honor a usable test override. Release builds
/// retain the shipped cache lifetime regardless of the environment.
#[test]
fn usage_cache_lifetime_is_thirty_seconds_unless_a_debug_build_is_told_otherwise() {
    assert_eq!(CACHE_MS, 30_000);
    assert_eq!(cache_ms_for(false, Some("1000")), CACHE_MS);
    assert_eq!(cache_ms_for(false, None), CACHE_MS);
    assert_eq!(cache_ms_for(true, None), CACHE_MS);
    assert_eq!(cache_ms_for(true, Some("1000")), 1000);
    assert_eq!(cache_ms_for(true, Some("soon")), CACHE_MS);
    assert_eq!(cache_ms_for(true, Some("-5")), CACHE_MS);
}

#[test]
fn usage_a_shorter_configured_cache_is_honoured() {
    let f = Fakes::new();
    let mut cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-prolite.json"));
    cfg.cache_ms = 1_000;
    let t0 = real_clock();
    check_all(&cfg, || t0);
    check_all(&cfg, || t0 + 999);
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (1, 1));
    check_all(&cfg, || t0 + 1_001);
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (2, 2));
}

#[test]
fn usage_concurrent_callers_share_one_check() {
    let f = Fakes::new();
    // Hold fixture answers while starting the second caller so it can
    // join the first probe before results are cached.
    let gate = f.path("gate");
    let hold = format!("{BOUNDED_UNTIL} [ -e '{}' ]; do tick; done", gate.display());
    let cfg = f.config(
        f.claude(&hold),
        f.codex(&hold, "codex-rate-limits-prolite.json"),
    );
    let a = {
        let cfg = cfg.clone();
        std::thread::spawn(move || check_all(&cfg, real_clock))
    };
    wait("the first check has started both harnesses", || {
        Ok((f.spawns("claude") == 1 && f.spawns("codex") == 1).then_some(()))
    });
    let b = {
        let cfg = cfg.clone();
        std::thread::spawn(move || check_all(&cfg, real_clock))
    };
    std::fs::write(&gate, "").unwrap();
    let (a, b) = (a.join().unwrap(), b.join().unwrap());
    assert_eq!(a, b);
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (1, 1));
}

/// Each fake waits for the other to start, so sequential probing would
/// make the first time out.
#[test]
fn usage_both_harnesses_are_asked_at_once() {
    let f = Fakes::new();
    let both = format!(
        "touch \"$d/started-$(basename \"$0\")\"\n\
         {BOUNDED_UNTIL} [ -e '{d}/started-claude' ] && [ -e '{d}/started-codex' ]; do tick; done",
        d = f.dir.path().display()
    );
    let cfg = f.config(
        f.claude(&both),
        f.codex(&both, "codex-rate-limits-prolite.json"),
    );
    let got = check_all(&cfg, real_clock);
    assert_eq!(got.claude_code.error, None, "{:?}", got.claude_code);
    assert_eq!(got.codex.error, None, "{:?}", got.codex);
}

/// Disable Claude settings sources to omit hooks, and require the explicit
/// MCP configuration, which names no servers for usage checks.
const LEAN_CLAUDE: [&str; 11] = [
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

#[test]
fn usage_claude_is_started_lean() {
    let f = Fakes::new();
    let cfg = f.config("claude".into(), "codex".into());
    assert_eq!(cfg.claude_argv(), LEAN_CLAUDE.map(String::from).to_vec());
}

/// The 20 October 2026 probe showed `-c mcp_servers={}` retains configured
/// servers. Disable each by name, plus hooks, plugins and apps as features.
#[test]
fn usage_codex_is_started_with_every_configured_mcp_server_off_by_name() {
    let f = Fakes::new();
    let cfg = f.config("claude".into(), "codex".into());
    let base: Vec<String> = [
        "app-server",
        "--disable",
        "hooks",
        "--disable",
        "plugins",
        "--disable",
        "apps",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(
        cfg.codex_argv().unwrap(),
        base,
        "no config file: nothing to name"
    );
    std::fs::write(
        cfg.codex_home.join("config.toml"),
        "model = \"x\"\n[mcp_servers.beta-2]\ncommand = \"b\"\n[mcp_servers.alpha]\ncommand = \"a\"\n",
    )
    .unwrap();
    let mut want = base.clone();
    want.extend(
        [
            "-c",
            "mcp_servers.alpha.enabled=false",
            "-c",
            "mcp_servers.beta-2.enabled=false",
        ]
        .map(String::from),
    );
    assert_eq!(cfg.codex_argv().unwrap(), want);
}

/// The 20 October 2026 probe showed dotted override names prevent Codex
/// startup. If a configured server cannot be disabled by name, skip Codex
/// rather than starting it with that server enabled.
#[test]
fn usage_codex_with_a_server_that_cannot_be_named_is_not_started() {
    let f = Fakes::new();
    let cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-prolite.json"));
    std::fs::write(
        cfg.codex_home.join("config.toml"),
        "[mcp_servers.\"mark.er\"]\ncommand = \"m\"\n",
    )
    .unwrap();
    assert!(cfg.codex_argv().is_err());
    let got = check_all(&cfg, real_clock);
    assert_eq!(
        got.codex.error.as_deref(),
        Some(error_sentence::SERVER_CANNOT_BE_TURNED_OFF)
    );
    assert_eq!(f.spawns("codex"), 0);
    assert_eq!(got.claude_code.error, None, "Claude is still asked");
}

/// Each harness uses a fresh empty owner-only folder to avoid loading project
/// configuration. The probe removes it after the process group terminates.
#[test]
fn usage_harnesses_run_lean_in_a_fresh_empty_folder_that_is_removed_after() {
    let f = Fakes::new();
    let cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-prolite.json"));
    check_all(&cfg, real_clock);
    let parent = std::fs::canonicalize(&cfg.dir).unwrap();
    let mut cwds = Vec::new();
    for (name, want) in [
        ("claude", cfg.claude_argv()),
        ("codex", cfg.codex_argv().unwrap()),
    ] {
        let (cwd, argv, held, mode) = f.recorded(name);
        assert_eq!(argv, want, "{name}");
        assert_eq!(
            Path::new(&cwd).parent(),
            Some(parent.as_path()),
            "{name} ran in {cwd}, not a folder of its own under usage-probe/"
        );
        assert_eq!(held, "0", "{name}'s folder held something when it started");
        assert_eq!(mode, "700", "{name}'s folder is not owner-only");
        assert!(
            !Path::new(&cwd).exists(),
            "{name}'s folder {cwd} outlived its check"
        );
        cwds.push(cwd);
    }
    assert_ne!(cwds[0], cwds[1], "the two harnesses shared one folder");
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
}

/// Stray files in `usage-probe/` must not prevent checks. Fresh child
/// working directories avoid reusing or manually emptying the parent.
#[test]
fn usage_a_stray_file_in_the_check_folder_does_not_stop_the_check() {
    let f = Fakes::new();
    let cfg = f.config(f.claude(""), f.codex("", "codex-rate-limits-prolite.json"));
    std::fs::create_dir_all(&cfg.dir).unwrap();
    std::fs::write(cfg.dir.join(".mcp.json"), "{}").unwrap();
    let got = check_all(&cfg, real_clock);
    assert_eq!(got.claude_code.error, None, "{:?}", got.claude_code);
    assert_eq!(got.codex.error, None, "{:?}", got.codex);
    for name in ["claude", "codex"] {
        let (cwd, _, held, _) = f.recorded(name);
        assert_eq!(held, "0", "{name} started beside the stray file");
        assert!(
            !Path::new(&cwd).exists(),
            "{name}'s folder outlived its check"
        );
    }
    let left: Vec<_> = std::fs::read_dir(&cfg.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from(".mcp.json")]);
}

#[test]
fn usage_what_a_harness_writes_into_its_folder_is_removed_with_it() {
    let f = Fakes::new();
    let cfg = f.config(
        f.claude("mkdir -p .claude && echo x > .claude/left-behind"),
        f.codex("echo x > left-behind", "codex-rate-limits-prolite.json"),
    );
    let got = check_all(&cfg, real_clock);
    assert_eq!((got.claude_code.error, got.codex.error), (None, None));
    assert_eq!(std::fs::read_dir(&cfg.dir).unwrap().count(), 0);
}

const ASKED: &str = "phone-a";

fn usage_frame(keys: &Keys, nonce: &str, issued_at: u64) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: "usage_limits".into(),
        content_type: "application/json".into(),
        body: Some(signed_body(
            keys,
            &serde_json::json!({"action": "usage_limits", "nonce": nonce, "issued_at": issued_at}),
        )),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn stop_frame(keys: &Keys, model_id: &str, nonce: &str) -> Frame {
    Frame {
        model_id: Some(model_id.into()),
        kind: "stop".into(),
        body: Some(signed_body(
            keys,
            &serde_json::json!({"action": "stop", "model_id": model_id, "nonce": nonce,
                                "issued_at": now_ms()}),
        )),
        ..usage_frame(keys, nonce, 0)
    }
}

/// Bind a daemon so sessionless refusals can be published. One-shot
/// control planes cannot append them. Collect actual link deliveries.
struct Daemon {
    _dir: tempfile::TempDir,
    cp: Arc<tunel_cp::daemon::Cp>,
    link: CollectedLink,
}

impl Daemon {
    fn sent(&self) -> Vec<CpToTun> {
        self.link.sent()
    }
}

fn daemon(f: &Fakes, claude: String, codex: String) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .claude_bin(claude)
        .codex_bin(codex)
        .bind();
    // Use a fixture Codex home because constructing argv reads its config.
    let home = f.path("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    tunel_cp::testing::configure_usage_probe(&cp, |cfg| cfg.codex_home = home);
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    Daemon {
        _dir: dir,
        cp,
        link,
    }
}

fn usage_answers(t: &Daemon) -> Vec<(String, serde_json::Value)> {
    t.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } if frame.kind == "usage_limits" => {
                Some((device_id, frame.body.unwrap_or_default()))
            }
            _ => None,
        })
        .collect()
}

fn refusals(t: &Daemon) -> Vec<serde_json::Value> {
    t.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } if frame.kind == "refused" => frame.body,
            _ => None,
        })
        .filter(|b| b["command"] == "usage_limits")
        .collect()
}

fn ask(t: &Daemon, frame: Frame) {
    tunel_cp::testing::deliver(
        &t.cp,
        TunToCp::Inbound {
            device_id: ASKED.into(),
            frame,
        },
    )
    .unwrap();
}

#[test]
fn usage_a_fresh_signed_ask_is_answered_to_the_asking_device_only_and_stored_nowhere() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    ask(&t, usage_frame(&keys, "u-1", now_ms()));
    let answers = wait("the usage_limits answer", || {
        let a = usage_answers(&t);
        Ok((!a.is_empty()).then_some(a))
    });
    assert_eq!(answers.len(), 1);
    let (device, body) = &answers[0];
    assert_eq!(device, ASKED);
    assert_eq!(body["claude-code"]["weekly"]["pct"], 70);
    assert_eq!(body["codex"]["weekly"]["pct"], 31);
    assert_eq!(body["codex"]["five_hour"]["pct"], 11);
    assert!(
        !t.sent().iter().any(|m| matches!(m,
            CpToTun::Deliver { frame, .. } if frame.kind == "usage_limits")),
        "a usage answer was published"
    );
}

#[test]
fn usage_a_stale_ask_is_refused_by_the_control_plane_and_starts_nothing() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    let long_ago = now_ms() - 2 * proto::freshness::FRESHNESS_WINDOW_MS;
    ask(&t, usage_frame(&keys, "u-stale", long_ago));
    let refused = wait("the stale ask's refusal", || {
        let r = refusals(&t);
        Ok((!r.is_empty()).then_some(r))
    });
    assert_eq!(refused[0]["because"], "stale");
    assert!(tunel_cp::testing::wait_for_inbound_workers(&t.cp));
    assert!(usage_answers(&t).is_empty());
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (0, 0));
}

#[test]
fn usage_an_unsigned_ask_is_refused_by_the_control_plane_and_starts_nothing() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    let unsigned = Frame {
        body: Some(
            serde_json::json!({"action": "usage_limits", "nonce": "u-bare",
                                      "issued_at": now_ms()}),
        ),
        ..usage_frame(&keys, "u-bare", now_ms())
    };
    ask(&t, unsigned);
    let refused = wait("the unsigned ask's refusal", || {
        let r = refusals(&t);
        Ok((!r.is_empty()).then_some(r))
    });
    assert_eq!(refused[0]["because"], "malformed");
    assert!(usage_answers(&t).is_empty());
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (0, 0));
}

#[test]
fn usage_a_replayed_ask_is_refused_by_the_control_plane() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    let frame = usage_frame(&keys, "u-once", now_ms());
    ask(&t, frame.clone());
    wait("the first answer", || {
        Ok((!usage_answers(&t).is_empty()).then_some(()))
    });
    ask(&t, frame);
    let refused = wait("the replay's refusal", || {
        let r = refusals(&t);
        Ok((!r.is_empty()).then_some(r))
    });
    assert_eq!(refused[0]["because"], "replayed");
    assert_eq!(usage_answers(&t).len(), 1, "the replay was answered");
}

/// Run the check on its own thread so Stop can be acknowledged while
/// both harnesses remain silent.
#[test]
fn usage_a_check_that_never_answers_does_not_delay_a_stop() {
    let f = Fakes::new();
    let silent = &format!("exec sleep {SILENT_SECS}");
    let t = daemon(&f, f.write("claude", silent), f.write("codex", silent));
    let expired = Arc::new(AtomicBool::new(false));
    {
        let expired = expired.clone();
        tunel_cp::testing::set_usage_clock(
            &t.cp,
            Arc::new(move || {
                real_clock()
                    + if expired.load(Ordering::SeqCst) {
                        3_600_000
                    } else {
                        0
                    }
            }),
        );
    }
    let keys = Keys::generate();
    ask(&t, usage_frame(&keys, "u-slow", now_ms()));
    wait_past(PROCESS_START, "both silent harnesses have started", || {
        Ok((f.spawns("claude") == 1 && f.spawns("codex") == 1).then_some(()))
    });
    ask(&t, stop_frame(&keys, "nobody-here", "s-1"));
    wait("the stop's ack", || {
        Ok(t.sent()
            .iter()
            .any(|m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind == "stop_ack"))
            .then_some(()))
    });
    assert!(
        usage_answers(&t).is_empty(),
        "the usage check had already finished, so this proves nothing about the stop"
    );
    // Advance the deadline to finish and reap the silent probes before test exit.
    expired.store(true, Ordering::SeqCst);
    let answers = wait("the usage check gives up", || {
        let a = usage_answers(&t);
        Ok((!a.is_empty()).then_some(a))
    });
    let body: HarnessLimits = serde_json::from_value(answers[0].1["claude-code"].clone()).unwrap();
    assert!(body.error.is_some());
}

/// The frame kind is unsigned. Require it to match the signed action
/// for both usage and Stop, with no process started after a mismatch.
#[test]
fn usage_a_payload_cannot_be_re_kinded_into_or_out_of_usage_limits() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    let as_stop = Frame {
        kind: "stop".into(),
        ..usage_frame(&keys, "u-as-stop", now_ms())
    };
    ask(&t, as_stop);
    let as_usage = Frame {
        kind: "usage_limits".into(),
        model_id: None,
        ..stop_frame(&keys, "m1", "s-as-usage")
    };
    ask(&t, as_usage);
    let all_refused = || -> Vec<serde_json::Value> {
        t.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Deliver { frame, .. } if frame.kind == "refused" => frame.body,
                _ => None,
            })
            .collect()
    };
    let refused = wait("both re-kinded payloads are refused", || {
        let r = all_refused();
        Ok((r.len() >= 2).then_some(r))
    });
    let mut got: Vec<(String, String)> = refused
        .iter()
        .map(|b| {
            (
                b["command"].as_str().unwrap_or_default().to_string(),
                b["because"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("stop".to_string(), "unknown_action".to_string()),
            ("usage_limits".to_string(), "unknown_action".to_string()),
        ]
    );
    assert!(tunel_cp::testing::wait_for_inbound_workers(&t.cp));
    assert!(usage_answers(&t).is_empty());
    assert_eq!((f.spawns("claude"), f.spawns("codex")), (0, 0));
}

/// The probe's drop guard clears the running flag after a probe panic so later
/// requests can start another check instead of waiting indefinitely.
#[test]
fn usage_a_check_that_panics_does_not_stop_later_asks_being_answered() {
    let f = Fakes::new();
    let t = daemon(&f, f.claude(""), f.codex("", "codex-rate-limits-plus.json"));
    let keys = Keys::generate();
    tunel_cp::testing::panic_next_usage_check(&t.cp);
    ask(&t, usage_frame(&keys, "u-panics", now_ms()));
    wait("the panicking check has let go", || {
        Ok((!tunel_cp::testing::usage_check_pending(&t.cp)).then_some(()))
    });
    ask(&t, usage_frame(&keys, "u-after", now_ms()));
    let answers = wait("an ask after the panic is answered", || {
        let a = usage_answers(&t);
        Ok((!a.is_empty()).then_some(a))
    });
    assert_eq!(answers[0].1["codex"]["weekly"]["pct"], 31);
}

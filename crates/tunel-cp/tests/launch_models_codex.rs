//! These tests use per-test shell harnesses to record each start's cwd and argv while checking model/list
//! parsing. The shared harness probe must start lean in a fresh empty folder, enforce a
//! deadline, kill the whole group, share concurrent reads and cache results.

use std::path::{Path, PathBuf};

use proto::frame::now_ms;
use proto::testing::wait;
use tunel_cp::harness_probe::Flight;
use tunel_cp::launch_models::codex::{
    configured_model, list_models, parse_model_list, CodexModels,
};
use tunel_cp::usage::{UsageProbeConfig, CACHE_MS};

/// Fixture polling is bounded independently of the feature under test: 500 ticks of 20 ms permit at
/// most ten seconds.
const BOUNDED_UNTIL: &str =
    "n=0; tick() { n=$((n+1)); [ $n -lt 500 ] || exit 3; sleep 0.02; }; until";

/// The lifetime limit bounds silent fixtures and their forked children even if probe cleanup fails.
const SILENT_SECS: u32 = 60;

/// The reply matches the app-server response shape captured on 31 August 2026. Include a hidden row and
/// nonalphabetical order because the wheel preserves Codex ordering.
const MODEL_LIST_REPLY: &str = r#"{"id":2,"result":{"data":[{"id":"gpt-5.6-terra","model":"gpt-5.6-terra","displayName":"GPT-5.6-Terra","hidden":false,"isDefault":false},{"id":"gpt-5.6-sol","model":"gpt-5.6-sol","displayName":"GPT-5.6-Sol","hidden":false,"isDefault":true},{"id":"gpt-internal-preview","model":"gpt-internal-preview","displayName":"Internal","hidden":true,"isDefault":false},{"id":"codex-mini","model":"codex-mini","displayName":"Codex Mini","isDefault":false}],"nextCursor":null}}"#;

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

    /// The generated script records pid, cwd, entry count, directory mode and each argv element before executing the
    /// fixture body.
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
        let (mut cwd, mut argv, mut held, mut mode) =
            (String::new(), Vec::new(), String::new(), String::new());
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

    /// Complete initialize/initialized, record model/list, run the injected pre-response
    /// action and keep stdin open after answering.
    fn codex(&self, before: &str) -> String {
        let reply = self.path("model-list.json");
        std::fs::write(&reply, format!("{MODEL_LIST_REPLY}\n")).unwrap();
        self.write(
            "codex",
            &format!(
                "IFS= read -r line\n\
                 echo '{{\"id\":1,\"result\":{{}}}}'\n\
                 IFS= read -r line\n\
                 IFS= read -r line\n\
                 printf '%s\\n' \"$line\" > \"$d/codex.asked\"\n\
                 {before}\n\
                 cat '{reply}'\n\
                 exec cat >/dev/null",
                reply = reply.display()
            ),
        )
    }

    fn config(&self, codex: String) -> UsageProbeConfig {
        let home = self.path("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        UsageProbeConfig::new(
            "claude-is-not-asked".into(),
            codex,
            self.path("usage-probe"),
            home,
        )
    }
}

fn real_clock() -> i64 {
    now_ms() as i64
}

/// The helper treats an unreaped zombie as gone.
fn gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

fn pid_in(path: &Path) -> i32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Model discovery uses ids accepted by turn/start, retaining harness order. A missing hidden flag means
/// visible.
#[test]
fn codex_model_list_offers_visible_ids_in_codex_order() {
    let reply: serde_json::Value = serde_json::from_str(MODEL_LIST_REPLY).unwrap();
    assert_eq!(
        parse_model_list(&reply),
        Some(vec![
            "gpt-5.6-terra".to_string(),
            "gpt-5.6-sol".to_string(),
            "codex-mini".to_string(),
        ])
    );
}

/// Distinguish unreadable replies from successfully read empty arrays so failures cannot
/// become empty offers.
#[test]
fn a_reply_without_a_data_array_is_unread() {
    for reply in [
        serde_json::json!({"id": 2, "error": {"code": -32601, "message": "unknown method"}}),
        serde_json::json!({"id": 2, "result": {}}),
        serde_json::json!({"id": 2, "result": {"data": {"id": "gpt-5.6-sol"}}}),
        serde_json::json!({"id": 2}),
    ] {
        assert_eq!(parse_model_list(&reply), None, "{reply}");
    }
    assert_eq!(
        parse_model_list(&serde_json::json!({"id": 2, "result": {"data": []}})),
        Some(Vec::new())
    );
}

/// Model discovery uses the weekly-limits lean start, disabling each configured MCP server by name. Verify a
/// fresh owner-only empty codex-models folder under usage-probe, model/list request 2 and
/// termination of the complete process group, including descendants.
#[test]
fn the_model_list_is_asked_lean_in_a_fresh_folder_and_the_group_is_killed() {
    let f = Fakes::new();
    let fork = format!(
        "sleep {SILENT_SECS} &\n\
         echo $! > \"$d/child.pid.tmp\" && mv \"$d/child.pid.tmp\" \"$d/child.pid\""
    );
    let cfg = f.config(f.codex(&fork));
    std::fs::write(
        cfg.codex_home.join("config.toml"),
        "[mcp_servers.alpha]\ncommand = \"a\"\n",
    )
    .unwrap();
    let flight = Flight::default();
    let got = list_models(&cfg, &flight, real_clock);
    assert_eq!(
        got,
        CodexModels {
            ids: vec![
                "gpt-5.6-terra".into(),
                "gpt-5.6-sol".into(),
                "codex-mini".into()
            ],
            read: true,
        }
    );

    let (cwd, argv, held, mode) = f.recorded("codex");
    assert_eq!(argv, cfg.codex_argv().unwrap());
    assert!(
        argv.iter().any(|a| a == "mcp_servers.alpha.enabled=false"),
        "{argv:?}"
    );
    let parent = std::fs::canonicalize(&cfg.dir).unwrap();
    let cwd = Path::new(&cwd);
    assert_eq!(cwd.parent(), Some(parent.as_path()), "{}", cwd.display());
    assert!(
        cwd.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("codex-models-"),
        "{}",
        cwd.display()
    );
    assert_eq!(held, "0", "the folder held something when Codex started");
    assert_eq!(mode, "700", "the folder is not owner-only");
    assert!(!cwd.exists(), "the folder outlived its check");

    let asked: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(f.path("codex.asked"))
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(asked["id"], 2);
    assert_eq!(asked["method"], "model/list");

    let (parent_pid, child) = (
        pid_in(&f.path("codex.spawns")),
        pid_in(&f.path("child.pid")),
    );
    wait("Codex and the child it forked are both gone", || {
        Ok((gone(parent_pid) && gone(child)).then_some(()))
    });
}

/// Model discovery rejects unreadable config without starting Codex, since a fallback full start could execute
/// hooks or MCP servers.
#[test]
fn an_unreadable_config_starts_no_codex_and_reads_as_unread() {
    let f = Fakes::new();
    let cfg = f.config(f.codex(""));
    std::fs::write(cfg.codex_home.join("config.toml"), "this is = = not toml").unwrap();
    let got = list_models(&cfg, &Flight::default(), real_clock);
    assert_eq!(
        got,
        CodexModels {
            ids: Vec::new(),
            read: false
        }
    );
    assert_eq!(f.spawns("codex"), 0);
}

#[test]
fn two_asks_inside_the_cache_start_one_codex() {
    let f = Fakes::new();
    let cfg = f.config(f.codex(""));
    let flight = Flight::default();
    let t0 = real_clock();
    let first = list_models(&cfg, &flight, || t0);
    let second = list_models(&cfg, &flight, || t0 + CACHE_MS - 1);
    assert_eq!(first, second);
    assert!(first.read);
    assert_eq!(f.spawns("codex"), 1);
    list_models(&cfg, &flight, || t0 + CACHE_MS + 1);
    assert_eq!(f.spawns("codex"), 2);
}

/// Model discovery shares one probe result among concurrent callers rather than starting multiple app-servers.
#[test]
fn concurrent_asks_share_one_start() {
    let f = Fakes::new();
    let gate = f.path("gate");
    let hold = format!("{BOUNDED_UNTIL} [ -e '{}' ]; do tick; done", gate.display());
    let cfg = f.config(f.codex(&hold));
    let flight = std::sync::Arc::new(Flight::<CodexModels>::default());
    let ask = || {
        let (cfg, flight) = (cfg.clone(), flight.clone());
        std::thread::spawn(move || list_models(&cfg, &flight, real_clock))
    };
    let a = ask();
    wait("the first ask has started Codex", || {
        Ok((f.spawns("codex") == 1).then_some(()))
    });
    let b = ask();
    std::fs::write(&gate, "").unwrap();
    let (a, b) = (a.join().unwrap(), b.join().unwrap());
    assert_eq!(a, b);
    assert!(a.read);
    assert_eq!(f.spawns("codex"), 1);
}

/// Advance the injected clock past the deadline only after the fixture forks. Return unread
/// and kill the whole process group without waiting for its natural timeout.
#[test]
fn a_codex_that_never_answers_is_abandoned_at_the_deadline() {
    let f = Fakes::new();
    let silent = format!(
        "sleep {SILENT_SECS} &\n\
         echo $! > \"$d/child.pid.tmp\" && mv \"$d/child.pid.tmp\" \"$d/child.pid\"\n\
         echo $$ > \"$d/parent.pid.tmp\" && mv \"$d/parent.pid.tmp\" \"$d/parent.pid\"\n\
         sleep {SILENT_SECS}\n\
         touch \"$d/outlived\""
    );
    let codex = f.write("codex", &silent);
    let cfg = f.config(codex);
    let parent_file = f.path("parent.pid");
    let deadline_ms = cfg.deadline_ms;
    let clock = move || {
        if parent_file.exists() {
            real_clock() + deadline_ms + 1
        } else {
            real_clock()
        }
    };
    let got = list_models(&cfg, &Flight::default(), clock);
    assert_eq!(
        got,
        CodexModels {
            ids: Vec::new(),
            read: false
        }
    );
    // The fixture touches `outlived` only if its own sleep completes. An absent file proves
    // the probe stopped at its deadline instead of waiting for the fixture to finish.
    assert!(
        !f.path("outlived").exists(),
        "the check outlasted the silent Codex"
    );
    let (parent, child) = (pid_in(&f.path("parent.pid")), pid_in(&f.path("child.pid")));
    wait(
        "the silent Codex and the child it forked are both gone",
        || Ok((gone(parent) && gone(child)).then_some(())),
    );
}

/// Resolve the default from the selected profile's model, then the top-level model. An absent
/// or unreadable config supplies no model.
#[test]
fn the_configured_model_follows_the_selected_profile_then_the_top_level_key() {
    let home = tempfile::tempdir().unwrap();
    let write = |text: &str| std::fs::write(home.path().join("config.toml"), text).unwrap();

    assert_eq!(configured_model(home.path()), None, "no file");

    write("model = \"gpt-5.6-sol\"\n");
    assert_eq!(
        configured_model(home.path()).as_deref(),
        Some("gpt-5.6-sol")
    );

    write(
        "model = \"gpt-5.6-sol\"\nprofile = \"fast\"\n\
         [profiles.fast]\nmodel = \"codex-mini\"\n\
         [profiles.deep]\nmodel = \"gpt-5.6-terra\"\n",
    );
    assert_eq!(configured_model(home.path()).as_deref(), Some("codex-mini"));

    // Fall back to the top-level model when the selected profile omits it.
    write(
        "model = \"gpt-5.6-sol\"\nprofile = \"fast\"\n\
         [profiles.fast]\nmodel_reasoning_effort = \"low\"\n\
         [profiles.deep]\nmodel = \"gpt-5.6-terra\"\n",
    );
    assert_eq!(
        configured_model(home.path()).as_deref(),
        Some("gpt-5.6-sol")
    );

    // A profile affects selection only when the top-level profile key selects it.
    write("[profiles.deep]\nmodel = \"gpt-5.6-terra\"\n");
    assert_eq!(configured_model(home.path()), None);

    // Fall back to the top-level model when the selected profile does not exist.
    write("model = \"gpt-5.6-sol\"\nprofile = \"gone\"\n");
    assert_eq!(
        configured_model(home.path()).as_deref(),
        Some("gpt-5.6-sol")
    );

    write("model = = \"broken\"\n");
    assert_eq!(configured_model(home.path()), None, "unparseable");
}

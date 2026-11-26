//! These tests exercise row offers, defaults, recents and launch validation with an injected clock,
//! per-test Codex shell fixtures and local HTTP fixtures for Ollama and its catalogue. No test
//! calls ollama.com. With no prior use, choose Codex's configured model or first listed model,
//! Claude's opus, and Ollama's first local model or, if absent, its first cloud model.
//!
//! The operator's words, for the default the wheel opens on: "When nothing has
//! been used yet, the wheel opens on the harness default: Codex's configured
//! `model` (`$CODEX_HOME/config.toml`; if it names none, the first model Codex
//! lists), Claude Code's opus, Ollama's first local model (if none, the first
//! cloud model)."

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::harness::{Harness, Provider};
use proto::payload::{LaunchModelEntry, ModelPlace};
use tunel_cp::launch_models::recents::{RecentModels, RECENTS_FILE, RECENT_LIMIT};
use tunel_cp::launch_models::{LaunchModels, LaunchRow, OllamaSource, HARNESS_MODELS};
use tunel_cp::ollama::Limits;
use tunel_cp::usage::UsageProbeConfig;

const CLAUDE: LaunchRow = LaunchRow {
    harness: Harness::ClaudeCode,
    provider: None,
};
const CODEX: LaunchRow = LaunchRow {
    harness: Harness::Codex,
    provider: None,
};
const OLLAMA: LaunchRow = LaunchRow {
    harness: Harness::Codex,
    provider: Some(Provider::Ollama),
};

/// The reply includes hidden and visible entries in nonalphabetical order to check filtering without
/// sorting.
const MODEL_LIST_REPLY: &str = r#"{"id":2,"result":{"data":[{"id":"gpt-5.6-terra","displayName":"GPT-5.6-Terra","hidden":false},{"id":"gpt-5.6-sol","displayName":"GPT-5.6-Sol","hidden":false},{"id":"gpt-internal-preview","displayName":"Internal","hidden":true},{"id":"codex-mini","displayName":"Codex Mini"}]}}"#;

/// The tags include a local model and a cloud model already pulled locally.
const LOCAL_TAGS: &str = r#"{"models":[
  {"name":"qwen3:0.6b","model":"qwen3:0.6b"},
  {"name":"gpt-oss:120b-cloud","model":"gpt-oss:120b-cloud","remote_host":"https://ollama.com:443"}
]}"#;

/// The tags include only a pulled cloud model to exercise cloud fallback.
const CLOUD_ONLY_TAGS: &str = r#"{"models":[
  {"name":"gpt-oss:120b-cloud","model":"gpt-oss:120b-cloud","remote_host":"https://ollama.com:443"}
]}"#;

/// Repeat the pulled cloud model under its catalogue spelling and add an unpulled model to
/// test deduplication.
const CATALOGUE: &str = r#"{"models":[{"name":"gpt-oss:120b"},{"name":"deepseek-v4-pro"}]}"#;

fn clock() -> i64 {
    1_000_000
}

fn http_fake(body: &str) -> String {
    let body = body.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            read_head(&mut conn);
            let _ = write!(
                conn,
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

fn read_head(conn: &mut TcpStream) {
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        if conn.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        raw.push(byte[0]);
    }
}

/// Release the bound port to obtain an address expected to refuse connections.
fn closed_port() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    base
}

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("codex-home")).unwrap();
        std::fs::create_dir_all(dir.path().join("store")).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn store(&self) -> PathBuf {
        self.path("store")
    }

    fn codex_config(&self, text: &str) {
        std::fs::write(self.path("codex-home").join("config.toml"), text).unwrap();
    }

    /// Complete the app-server handshake and model/list response while keeping stdin open,
    /// matching the real harness lifecycle.
    fn codex(&self, reply: &str) -> String {
        let reply_file = self.path("model-list.json");
        std::fs::write(&reply_file, format!("{reply}\n")).unwrap();
        let path = self.path("codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 IFS= read -r line\n\
                 echo '{{\"id\":1,\"result\":{{}}}}'\n\
                 IFS= read -r line\n\
                 IFS= read -r line\n\
                 cat '{}'\n\
                 exec cat >/dev/null\n",
                reply_file.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    fn probe(&self, codex_bin: String) -> UsageProbeConfig {
        UsageProbeConfig::new(
            "claude-is-not-asked".into(),
            codex_bin,
            self.path("usage-probe"),
            self.path("codex-home"),
        )
    }

    fn ollama(&self, base: String, catalog: Option<String>) -> OllamaSource {
        OllamaSource {
            base,
            catalog,
            limits: Limits {
                timeout: Duration::from_secs(5),
                load_timeout: Duration::from_secs(5),
            },
            catalog_timeout: Duration::from_secs(5),
        }
    }

    fn models(&self, ollama_base: String) -> LaunchModels {
        LaunchModels::new(
            self.probe(self.codex(MODEL_LIST_REPLY)),
            &self.store(),
            self.ollama(ollama_base, None),
        )
    }
}

fn entry(id: &str, label: &str, place: Option<ModelPlace>) -> LaunchModelEntry {
    LaunchModelEntry {
        id: id.into(),
        label: label.into(),
        place,
    }
}

fn ids(models: &[LaunchModelEntry]) -> Vec<&str> {
    models.iter().map(|m| m.id.as_str()).collect()
}

fn on_disk(store: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(store.join(RECENTS_FILE)).unwrap()).unwrap()
}

#[test]
fn row_keys_are_the_harness_word_and_the_provider() {
    assert_eq!(CLAUDE.key(), "claude-code");
    assert_eq!(CODEX.key(), "codex");
    assert_eq!(OLLAMA.key(), "codex/ollama");
}

#[test]
fn claude_offer_is_the_four_aliases_with_opus_as_default() {
    let s = Setup::new();
    let offer = s.models(closed_port()).offer(CLAUDE, clock);
    let want: Vec<_> = HARNESS_MODELS.iter().map(|a| entry(a, a, None)).collect();
    assert_eq!(offer.models, want);
    assert_eq!(offer.default.as_deref(), Some("opus"));
    assert!(offer.complete);
    assert!(!offer.unreachable);
}

#[test]
fn codex_offer_is_the_visible_list_and_its_default_is_the_configured_model() {
    let s = Setup::new();
    s.codex_config("model = \"gpt-5.6-sol\"\n");
    let offer = s.models(closed_port()).offer(CODEX, clock);
    assert_eq!(
        offer.models,
        vec![
            entry("gpt-5.6-terra", "gpt-5.6-terra", None),
            entry("gpt-5.6-sol", "gpt-5.6-sol", None),
            entry("codex-mini", "codex-mini", None),
        ]
    );
    assert_eq!(offer.default.as_deref(), Some("gpt-5.6-sol"));
    assert!(offer.complete);
    assert!(!offer.unreachable);
}

#[test]
fn codex_default_is_the_first_listed_when_the_config_names_none() {
    let s = Setup::new();
    s.codex_config("");
    let offer = s.models(closed_port()).offer(CODEX, clock);
    assert_eq!(offer.default.as_deref(), Some("gpt-5.6-terra"));
    assert_eq!(
        ids(&offer.models),
        ["gpt-5.6-terra", "gpt-5.6-sol", "codex-mini"]
    );
}

/// Offer a configured model even if model/list omits it, because an unchanged Codex launch
/// would still select it.
#[test]
fn a_configured_model_codex_does_not_list_is_offered_and_is_the_default() {
    let s = Setup::new();
    s.codex_config("model = \"gpt-private\"\n");
    let models = s.models(closed_port());
    let answer = models.answer(CODEX, "n", clock);
    assert_eq!(
        answer.models,
        vec![
            entry("gpt-5.6-terra", "gpt-5.6-terra", None),
            entry("gpt-5.6-sol", "gpt-5.6-sol", None),
            entry("codex-mini", "codex-mini", None),
            entry("gpt-private", "gpt-private", None),
        ]
    );
    assert_eq!(answer.default.as_deref(), Some("gpt-private"));
    assert!(models.check_offered(CODEX, "gpt-private").is_ok());
    assert!(models.check_offered(CODEX, "gpt-retired").is_err());
}

#[test]
fn codex_offer_that_cannot_be_read_is_unreachable_and_incomplete() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.path("no-codex-here").display().to_string()),
        &s.store(),
        s.ollama(closed_port(), None),
    );
    let offer = models.offer(CODEX, clock);
    assert!(offer.models.is_empty());
    assert_eq!(offer.default, None);
    assert!(offer.unreachable);
    assert!(!offer.complete);
}

#[test]
fn ollama_offer_carries_places_and_a_pulled_cloud_model_once() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.codex(MODEL_LIST_REPLY)),
        &s.store(),
        s.ollama(http_fake(LOCAL_TAGS), Some(http_fake(CATALOGUE))),
    );
    let offer = models.offer(OLLAMA, clock);
    assert_eq!(
        offer.models,
        vec![
            entry("qwen3:0.6b", "qwen3:0.6b", Some(ModelPlace::Local)),
            entry(
                "gpt-oss:120b-cloud",
                "gpt-oss:120b",
                Some(ModelPlace::Cloud)
            ),
            entry(
                "deepseek-v4-pro:cloud",
                "deepseek-v4-pro",
                Some(ModelPlace::Cloud)
            ),
        ]
    );
    assert!(offer.complete);
    assert!(!offer.unreachable);
}

#[test]
fn ollama_default_is_the_first_local_model_or_else_the_first_cloud_one() {
    let default_for = |tags: &str, catalogue: Option<&str>| {
        let s = Setup::new();
        let models = LaunchModels::new(
            s.probe(s.codex(MODEL_LIST_REPLY)),
            &s.store(),
            s.ollama(http_fake(tags), catalogue.map(http_fake)),
        );
        models.offer(OLLAMA, clock).default
    };
    // Place cloud first to prove the local default is selected by location rather than list
    // position.
    let mixed = r#"{"models":[
      {"name":"gpt-oss:120b-cloud","remote_host":"https://ollama.com:443"},
      {"name":"qwen3:0.6b"}
    ]}"#;
    assert_eq!(default_for(mixed, None).as_deref(), Some("qwen3:0.6b"));
    // Use the first cloud model only when no local model is offered.
    assert_eq!(
        default_for(CLOUD_ONLY_TAGS, Some(CATALOGUE)).as_deref(),
        Some("gpt-oss:120b-cloud")
    );
    assert_eq!(
        default_for(r#"{"models":[]}"#, Some(CATALOGUE)).as_deref(),
        Some("gpt-oss:120b-cloud")
    );
    assert_eq!(default_for(r#"{"models":[]}"#, None), None);
}

#[test]
fn ollama_offer_without_the_catalogue_is_the_local_list_and_incomplete() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.codex(MODEL_LIST_REPLY)),
        &s.store(),
        s.ollama(http_fake(LOCAL_TAGS), Some(closed_port())),
    );
    let offer = models.offer(OLLAMA, clock);
    assert_eq!(ids(&offer.models), ["qwen3:0.6b", "gpt-oss:120b-cloud"]);
    assert!(!offer.complete);
    assert!(!offer.unreachable);
}

#[test]
fn ollama_unreachable_locally_is_unreachable_even_when_the_catalogue_answers() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.codex(MODEL_LIST_REPLY)),
        &s.store(),
        s.ollama(closed_port(), Some(http_fake(CATALOGUE))),
    );
    let offer = models.offer(OLLAMA, clock);
    assert!(offer.models.is_empty());
    assert_eq!(offer.default, None);
    assert!(offer.unreachable);
    assert!(!offer.complete);
}

#[test]
fn recent_is_newest_first_deduplicated_and_capped() {
    let s = Setup::new();
    let recents = RecentModels::open(&s.store());
    for id in ["a", "b", "a"] {
        recents.record(CLAUDE, id);
    }
    assert_eq!(recents.list(CLAUDE), ["a", "b"]);
    for id in ["c", "d", "e", "f", "g"] {
        recents.record(CLAUDE, id);
    }
    let want = ["g", "f", "e", "d", "c"];
    assert_eq!(RECENT_LIMIT, want.len());
    assert_eq!(recents.list(CLAUDE), want);
}

#[test]
fn recents_are_kept_per_row() {
    let s = Setup::new();
    let models = s.models(closed_port());
    models.record(CLAUDE, "sonnet");
    models.record(CODEX, "gpt-5.6-sol");
    assert_eq!(models.answer(CLAUDE, "n1", clock).recent, ["sonnet"]);
    assert_eq!(models.answer(CODEX, "n2", clock).recent, ["gpt-5.6-sol"]);
}

#[test]
fn an_answer_carries_its_nonce_the_offer_and_the_default() {
    let s = Setup::new();
    let models = s.models(closed_port());
    let answer = models.answer(CLAUDE, "n-1", clock);
    assert_eq!(answer.nonce, "n-1");
    assert_eq!(ids(&answer.models), HARNESS_MODELS);
    assert_eq!(answer.default.as_deref(), Some("opus"));
    assert!(answer.recent.is_empty());
    assert!(!answer.unreachable);
}

#[test]
fn recent_leaves_out_a_model_no_longer_offered_but_keeps_it_on_disk() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.codex(MODEL_LIST_REPLY)),
        &s.store(),
        s.ollama(http_fake(LOCAL_TAGS), None),
    );
    models.record(OLLAMA, "qwen3:0.6b");
    models.record(OLLAMA, "llama-removed:8b");
    let answer = models.answer(OLLAMA, "n", clock);
    assert_eq!(answer.recent, ["qwen3:0.6b"]);
    assert_eq!(
        on_disk(&s.store())["rows"]["codex/ollama"],
        serde_json::json!(["llama-removed:8b", "qwen3:0.6b"])
    );
}

#[test]
fn recents_survive_a_restart() {
    let s = Setup::new();
    {
        let recents = RecentModels::open(&s.store());
        recents.record(CLAUDE, "haiku");
        recents.record(CLAUDE, "fable");
        recents.record(OLLAMA, "qwen3:0.6b");
    }
    let file = on_disk(&s.store());
    assert_eq!(file["version"], 1);
    let reopened = RecentModels::open(&s.store());
    assert_eq!(reopened.list(CLAUDE), ["fable", "haiku"]);
    assert_eq!(reopened.list(OLLAMA), ["qwen3:0.6b"]);
    assert!(reopened.list(CODEX).is_empty());
}

#[test]
fn an_unreadable_recents_file_reads_as_empty_and_is_replaced_on_the_next_record() {
    for garbage in [
        "not json",
        r#"{"version":2,"rows":{"claude-code":["opus"]}}"#,
    ] {
        let s = Setup::new();
        std::fs::write(s.store().join(RECENTS_FILE), garbage).unwrap();
        let recents = RecentModels::open(&s.store());
        assert!(recents.list(CLAUDE).is_empty(), "{garbage}");
        recents.record(CLAUDE, "sonnet");
        assert_eq!(
            on_disk(&s.store()),
            serde_json::json!({"version": 1, "rows": {"claude-code": ["sonnet"]}})
        );
    }
}

/// Publish recent models in memory before persistence so readers can return the updated list
/// while a file write is blocked.
#[test]
fn a_list_is_answered_while_a_write_is_held() {
    let s = Setup::new();
    let recents = std::sync::Arc::new(RecentModels::open(&s.store()));
    let hold = recents.hold_next_write();
    let writer = {
        let recents = recents.clone();
        std::thread::spawn(move || recents.record(CLAUDE, "haiku"))
    };
    hold.arrived.recv().unwrap();
    assert_eq!(recents.list(CLAUDE), ["haiku"]);
    assert!(
        !s.store().join(RECENTS_FILE).exists(),
        "the write was not held"
    );
    hold.release.send(()).unwrap();
    writer.join().unwrap();
    assert_eq!(
        on_disk(&s.store())["rows"]["claude-code"],
        serde_json::json!(["haiku"])
    );
}

#[test]
fn check_offered_refuses_a_model_missing_from_the_last_complete_offer() {
    let s = Setup::new();
    let models = s.models(closed_port());
    models.answer(CODEX, "n", clock);
    assert!(models.check_offered(CODEX, "gpt-5.6-sol").is_ok());
    assert!(models.check_offered(CODEX, "gpt-retired").is_err());
    // Offer validation is per row. With no Claude answer yet, its check must remain
    // permissive.
    assert!(models.check_offered(CLAUDE, "gpt-retired").is_ok());
    models.answer(CLAUDE, "n2", clock);
    assert!(models.check_offered(CLAUDE, "gpt-retired").is_err());
    assert!(models.check_offered(CLAUDE, "opus").is_ok());
}

#[test]
fn check_offered_passes_when_no_offer_was_answered_or_it_was_incomplete() {
    let s = Setup::new();
    let models = LaunchModels::new(
        s.probe(s.path("no-codex-here").display().to_string()),
        &s.store(),
        s.ollama(http_fake(LOCAL_TAGS), Some(closed_port())),
    );
    assert!(models.check_offered(OLLAMA, "anything").is_ok());
    models.answer(OLLAMA, "n", clock);
    // An incomplete catalogue cannot establish that an absent cloud model is unavailable.
    assert!(models
        .check_offered(OLLAMA, "deepseek-v4-pro:cloud")
        .is_ok());
    models.answer(CODEX, "n2", clock);
    assert!(models.check_offered(CODEX, "gpt-5.6-sol").is_ok());
}

/// Order cached offers by request generation, not completion time. An older HTTP response can
/// finish after and must not replace a newer offer used for validation.
#[test]
fn an_older_answer_finishing_last_does_not_replace_a_newer_one() {
    use std::sync::mpsc::channel;
    let (held_tx, held) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let local = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let reply = |conn: &mut TcpStream, body: &str| {
            let _ = write!(
                conn,
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        };
        // Hold the earlier request and return qwen3:0.6b after release.
        let (mut first, _) = listener.accept().unwrap();
        read_head(&mut first);
        held_tx.send(()).unwrap();
        // Return the newer request first, without qwen3:0.6b.
        let (mut second, _) = listener.accept().unwrap();
        read_head(&mut second);
        reply(&mut second, CLOUD_ONLY_TAGS);
        drop(second);
        let _ = release_rx.recv();
        reply(&mut first, LOCAL_TAGS);
    });
    let s = Setup::new();
    let models = std::sync::Arc::new(LaunchModels::new(
        s.probe(s.codex(MODEL_LIST_REPLY)),
        &s.store(),
        s.ollama(local, Some(http_fake(CATALOGUE))),
    ));
    let older = {
        let models = models.clone();
        std::thread::spawn(move || models.answer(OLLAMA, "older", clock))
    };
    held.recv().unwrap();
    let newer = models.answer(OLLAMA, "newer", clock);
    assert!(!ids(&newer.models).contains(&"qwen3:0.6b"));
    release.send(()).unwrap();
    let older = older.join().unwrap();
    assert!(
        ids(&older.models).contains(&"qwen3:0.6b"),
        "the older ask's own answer"
    );
    assert!(
        models.check_offered(OLLAMA, "qwen3:0.6b").is_err(),
        "the check read the older offer"
    );
}

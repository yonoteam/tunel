use super::*;
use proto::harness::Provider;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use tunel_cp::ollama::OLLAMA_LOAD_TIMEOUT;

const TAGS: &str = include_str!("../../../../../tests/fixtures/ollama/api-tags.json");
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fake-codex-journal.sh"
);

type Answer = dyn Fn(&str, &str) -> Option<(u16, String)> + Send + Sync;

/// A fake Ollama. The closure `answer` returns `(status, body)` for each
/// request, or `None` to hold the connection open without a response until
/// the fake is dropped. Every request is recorded as "METHOD path".
struct FakeOllama {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    _release: Sender<()>,
}

impl FakeOllama {
    fn start(
        answer: impl Fn(&str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> FakeOllama {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (release, held) = channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let answer = Arc::new(answer);
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                let (answer, log, held) =
                    (Arc::clone(&answer), Arc::clone(&log), Arc::clone(&held));
                std::thread::spawn(move || serve(conn, &*answer, &log, &held));
            }
        });
        FakeOllama {
            base,
            seen,
            _release: release,
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(
    mut conn: TcpStream,
    answer: &Answer,
    log: &Mutex<Vec<String>>,
    held: &Mutex<Receiver<()>>,
) {
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        if conn.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        raw.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&raw).to_string();
    let mut first = head.lines().next().unwrap().split_whitespace();
    let (method, path) = (
        first.next().unwrap().to_string(),
        first.next().unwrap().to_string(),
    );
    let length = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    let _ = conn.read_exact(&mut body);
    log.lock().unwrap().push(format!("{method} {path}"));
    match answer(&method, &path) {
        Some((status, text)) => {
            let _ = write!(
                conn,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
        // The connection stays open until the fake is dropped, which drops
        // the sender and ends `recv`.
        None => {
            let _ = held.lock().unwrap().recv();
        }
    }
}

fn ollama_args(dir: &std::path::Path, harness_model: &str) -> StartArgs {
    StartArgs {
        model_id: "tunel-abcd".into(),
        dir: dir.to_path_buf(),
        harness_bin: FIXTURE.into(),
        mcp_enabled: false,
        claude_correlated_echo_acceptance_enabled: false,
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: Some(harness_model.into()),
        provider: Some(Provider::Ollama),
        authority_generation: None,
        authority_revision: None,
    }
}

/// The result of one start: the app-server's argv, the methods the shim
/// sent it, the `thread/start` params, and every `available` list sent to
/// the control plane.
struct Run {
    argv: Vec<String>,
    methods: Vec<String>,
    thread_params: Value,
    offers: Vec<Vec<String>>,
}

impl Run {
    /// Returns the argv's `model_catalog_json` value parsed as TOML, as
    /// Codex parses it, or `None` when the flag is absent.
    fn catalog_flag(&self) -> Option<String> {
        let raw = self
            .argv
            .iter()
            .find_map(|a| a.strip_prefix("model_catalog_json="))?;
        let table: toml::Table = toml::from_str(&format!("v = {raw}"))
            .unwrap_or_else(|e| panic!("not a TOML value: {raw}: {e}"));
        Some(
            table["v"]
                .as_str()
                .unwrap_or_else(|| panic!("not a TOML string: {raw}"))
                .to_string(),
        )
    }

    /// Returns the argv without the catalog flag, for assertions about the
    /// provider and the window.
    fn argv_without_catalog(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.argv.len() {
            if self.argv[i] == "-c"
                && self
                    .argv
                    .get(i + 1)
                    .is_some_and(|a| a.starts_with("model_catalog_json="))
            {
                i += 2;
                continue;
            }
            out.push(self.argv[i].clone());
            i += 1;
        }
        out
    }
}

/// The path at which a fake Ollama serves the cloud catalogue.
const CATALOGUE_PATH: &str = "/cloud/api/tags";

/// A cloud catalogue: one model already pulled here (`gemma4:31b`, run as
/// `gemma4:31b-cloud`) and one that is not (`glm-5.3`, run as
/// `glm-5.3:cloud`).
const CATALOGUE: &str = r#"{"models":[{"name":"gemma4:31b"},{"name":"glm-5.3"}]}"#;

fn run(args: &StartArgs, ollama_base: &str) -> Run {
    run_limited(args, ollama_base, tunel_cp::ollama::LIMITS)
}

fn run_limited(args: &StartArgs, ollama_base: &str, limits: tunel_cp::ollama::Limits) -> Run {
    run_with(args, ollama_base, None, limits, &args.dir.clone())
}

/// Starts with the Ollama service's `OLLAMA_CONTEXT_LENGTH` given.
fn run_with_service_length(args: &StartArgs, ollama_base: &str, length: u64) -> Run {
    run_full(
        args,
        ollama_base,
        None,
        tunel_cp::ollama::LIMITS,
        &args.dir.clone(),
        Some(length),
    )
}

fn run_catalogued(args: &StartArgs, ollama_base: &str) -> Run {
    let url = format!("{ollama_base}{CATALOGUE_PATH}");
    run_with(
        args,
        ollama_base,
        Some(&url),
        tunel_cp::ollama::LIMITS,
        &args.dir.clone(),
    )
}

fn run_with(
    args: &StartArgs,
    ollama_base: &str,
    catalog: Option<&str>,
    limits: tunel_cp::ollama::Limits,
    catalog_dir: &std::path::Path,
) -> Run {
    run_full(args, ollama_base, catalog, limits, catalog_dir, None)
}

fn run_full(
    args: &StartArgs,
    ollama_base: &str,
    catalog: Option<&str>,
    limits: tunel_cp::ollama::Limits,
    catalog_dir: &std::path::Path,
    service_length: Option<u64>,
) -> Run {
    let mut started = start_with_ollama(
        args,
        Duration::from_secs(5),
        ollama_base,
        catalog,
        limits,
        tunel_cp::ollama::OLLAMA_CATALOG_TIMEOUT,
        catalog_dir,
        service_length,
    )
    .unwrap_or_else(|failure| panic!("the thread did not start: {}", failure.error));
    let mut offers = Vec::new();
    while let Some(message) = started.source.next_message() {
        if let ShimToCp::HarnessModelState { available, .. } = message {
            offers.push(available);
        }
    }
    started.source.wait();
    let argv = std::fs::read_to_string(args.dir.join("codex-argv"))
        .expect("the fixture wrote its argv")
        .lines()
        .map(str::to_string)
        .collect();
    let sent: Vec<Value> = std::fs::read_to_string(args.dir.join("codex-requests.jsonl"))
        .expect("the fixture wrote its requests")
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON line"))
        .collect();
    let methods = sent
        .iter()
        .filter_map(|m| m["method"].as_str().map(str::to_string))
        .collect();
    let thread_params = sent
        .iter()
        .find(|m| m["method"] == "thread/start")
        .map(|m| m["params"].clone())
        .unwrap_or(Value::Null);
    Run {
        argv,
        methods,
        thread_params,
        offers,
    }
}

/// Returns the last `n` arguments before the lean-start overrides at the end
/// of an Ollama session's argv, ignoring any MCP server overrides the
/// machine's config adds after them.
fn tail(argv: &[String], n: usize) -> Vec<&str> {
    let end = argv
        .iter()
        .position(|a| a == "features.hooks=false")
        .map_or(argv.len(), |i| i - 1);
    let argv = &argv[..end];
    argv[argv.len().saturating_sub(n)..]
        .iter()
        .map(String::as_str)
        .collect()
}

const NO_CONFIG: &str = "/nonexistent/config.toml";

fn lean_base() -> Vec<String> {
    [
        "-c",
        "features.hooks=false",
        "-c",
        "features.plugins=false",
        "-c",
        "features.apps=false",
    ]
    .map(String::from)
    .to_vec()
}

#[test]
fn an_ollama_app_server_is_told_its_provider_and_the_window_ollama_serves() {
    let bin = std::path::Path::new("/usr/local/bin/tunel-resident");
    let none = std::path::Path::new(NO_CONFIG);
    let windowed = app_server_args(
        bin,
        false,
        Some(&OllamaLaunch {
            window: Some(4096),
            catalog: None,
        }),
        none,
    );
    let plain_false = app_server_args(bin, false, None, none);
    let cut = windowed.len() - 6;
    assert_eq!(&windowed[cut..], &lean_base()[..]);
    assert_eq!(
        tail(&windowed[..cut], 4),
        [
            "-c",
            "model_provider=ollama",
            "-c",
            "model_context_window=4096"
        ]
    );
    assert_eq!(
        &windowed[..cut - 4],
        &plain_false[..],
        "the provider overrides must come after every existing override"
    );
    let unwindowed = app_server_args(
        bin,
        false,
        Some(&OllamaLaunch {
            window: None,
            catalog: None,
        }),
        none,
    );
    assert_eq!(
        tail(&unwindowed[..unwindowed.len() - 6], 2),
        ["-c", "model_provider=ollama"]
    );
    assert!(
        !unwindowed
            .iter()
            .any(|a| a.contains("model_context_window")),
        "{unwindowed:?}"
    );
    let plain = app_server_args(bin, true, None, none);
    assert!(
        !plain.iter().any(|a| a.contains("model_provider")
            || a.contains("model_context_window")
            || a == "features.hooks=false"),
        "a resident not on Ollama was given a provider or a lean start: {plain:?}"
    );
    assert!(
        !windowed.iter().any(|a| a.starts_with("model=")),
        "the model travels in thread params, never as an override: {windowed:?}"
    );
}

fn ollama_args_with_config(text: Option<&str>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
    }
    let bin = std::path::Path::new("/usr/local/bin/tunel-resident");
    app_server_args(
        bin,
        true,
        Some(&OllamaLaunch {
            window: Some(65536),
            catalog: None,
        }),
        &path,
    )
}

/// Returns every argument an Ollama session adds after the provider
/// overrides.
fn lean_part(args: &[String]) -> Vec<String> {
    let at = args
        .iter()
        .position(|a| a == "model_context_window=65536")
        .unwrap();
    args[at + 1..].to_vec()
}

#[test]
fn an_ollama_session_turns_off_every_configured_mcp_server_but_its_own() {
    let args = ollama_args_with_config(Some(
        "[mcp_servers.zeta]\ncommand = \"z\"\n[mcp_servers.tunel]\ncommand = \"t\"\n[mcp_servers.alpha]\ncommand = \"a\"\n",
    ));
    let mut want = lean_base();
    want.extend(
        [
            "-c",
            "mcp_servers.alpha.enabled=false",
            "-c",
            "mcp_servers.zeta.enabled=false",
        ]
        .map(String::from),
    );
    assert_eq!(lean_part(&args), want);
    assert!(
        args.iter()
            .any(|a| a.starts_with("mcp_servers.tunel.command=")),
        "tunel's own server must still be injected: {args:?}"
    );
}

#[test]
fn an_ollama_session_with_no_config_is_lean_with_nothing_to_turn_off() {
    let args = ollama_args_with_config(None);
    assert_eq!(lean_part(&args), lean_base());
}

#[test]
fn an_ollama_session_with_an_unparsable_config_still_starts_lean() {
    let args = ollama_args_with_config(Some("this is [not toml"));
    assert_eq!(lean_part(&args), lean_base());
}

/// The catalog flag follows the provider override as a quoted TOML string,
/// so a path containing a space or a quote stays one value.
#[test]
fn the_catalog_flag_is_a_quoted_toml_string_after_the_provider() {
    let bin = std::path::Path::new("/usr/local/bin/tunel-resident");
    let none = std::path::Path::new(NO_CONFIG);
    let args = app_server_args(
        bin,
        false,
        Some(&OllamaLaunch {
            window: Some(4096),
            catalog: Some(r#"/run/a b/c"d.json"#.into()),
        }),
        none,
    );
    let tail = tail(&args, 6);
    assert_eq!(tail[..2], ["-c", "model_provider=ollama"]);
    assert_eq!(tail[2], "-c");
    assert_eq!(tail[4..], ["-c", "model_context_window=4096"]);
    let raw = tail[3]
        .strip_prefix("model_catalog_json=")
        .unwrap_or_else(|| panic!("no catalog flag after the provider: {tail:?}"));
    // Codex parses the text after `=` as TOML, so the path must parse back
    // whole as a TOML string. A bare path does not parse.
    let table: toml::Table = toml::from_str(&format!("v = {raw}"))
        .unwrap_or_else(|e| panic!("not a TOML value: {raw}: {e}"));
    assert_eq!(table["v"].as_str(), Some(r#"/run/a b/c"d.json"#));
}

/// The fake Ollama for the offer tests: the three local models of
/// `api-tags.json`, the catalogue at [`CATALOGUE_PATH`] answered by
/// `catalogue`, a cloud `/api/show`, and a local load that serves
/// `qwen3:0.6b` with a context length of 4096.
fn fake_with_catalogue(catalogue: Option<(u16, String)>) -> FakeOllama {
    let loaded = Arc::new(Mutex::new(false));
    FakeOllama::start(move |_, path| match path {
        "/api/tags" => Some((200, TAGS.to_string())),
        CATALOGUE_PATH => catalogue.clone(),
        "/api/show" => Some((
            200,
            r#"{"model_info":{"glm.context_length":202752}}"#.into(),
        )),
        "/api/generate" => {
            *loaded.lock().unwrap() = true;
            Some((200, r#"{"done":true}"#.into()))
        }
        "/api/ps" if *loaded.lock().unwrap() => Some((
            200,
            r#"{"models":[{"name":"qwen3:0.6b","model":"qwen3:0.6b","context_length":4096}]}"#
                .into(),
        )),
        "/api/ps" => Some((200, r#"{"models":[]}"#.into())),
        _ => Some((404, String::new())),
    })
}

/// A local model is listed, loaded, and its served window read back. The
/// offer lists this computer's models, then the cloud catalogue's models
/// under the names they run by, with a pulled cloud model listed once. The
/// shim never sends `model/list`, because under the Ollama provider it
/// returns OpenAI's models.
///
/// Every model runnable without a download must be offered: models on this computer
/// labelled local and Ollama's cloud catalogue labelled cloud. A cloud model already
/// pulled must appear once.
#[test]
fn an_ollama_session_offers_local_and_cloud_models_by_run_name() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with_catalogue(Some((200, CATALOGUE.into())));
    let run = run_catalogued(&ollama_args(dir.path(), "qwen3:0.6b"), &fake.base);
    assert_eq!(
        tail(&run.argv_without_catalog(), 4),
        [
            "-c",
            "model_provider=ollama",
            "-c",
            "model_context_window=4096"
        ]
    );
    assert!(
        !run.methods.iter().any(|m| m == "model/list"),
        "an Ollama resident asked Codex for its list: {:?}",
        run.methods
    );
    assert_eq!(run.thread_params["model"], "qwen3:0.6b");
    let names: Vec<String> = [
        "gemma4:31b-cloud",
        "qwen3:0.6b",
        "nemotron-3-ultra:cloud",
        "glm-5.3:cloud",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(run.offers.last(), Some(&names), "{:?}", run.offers);
    assert!(
        run.offers
            .iter()
            .flatten()
            .all(|name| name != "gpt-fake-from-model-list"),
        "{:?}",
        run.offers
    );
    assert!(fake.seen().contains(&"POST /api/generate".to_string()));
}

/// A model listed only by the cloud catalogue is treated as a cloud model.
/// Its window comes from `/api/show`, and the shim neither loads it nor
/// looks for it among the loaded models.
#[test]
fn an_unpulled_cloud_choice_skips_the_local_load_and_reads_its_window_from_show() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with_catalogue(Some((200, CATALOGUE.into())));
    let run = run_catalogued(&ollama_args(dir.path(), "glm-5.3:cloud"), &fake.base);
    assert_eq!(
        tail(&run.argv_without_catalog(), 4),
        [
            "-c",
            "model_provider=ollama",
            "-c",
            "model_context_window=202752"
        ]
    );
    let seen = fake.seen();
    assert!(seen.contains(&"POST /api/show".to_string()), "{seen:?}");
    assert!(
        !seen
            .iter()
            .any(|r| r == "GET /api/ps" || r == "POST /api/generate"),
        "an unpulled cloud model was looked for locally: {seen:?}"
    );
}

/// When the catalogue request fails, the offer is the local list plus the
/// launched model, classified as a cloud model by its `:cloud` tag.
#[test]
fn the_launched_model_is_offered_even_when_the_catalogue_did_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with_catalogue(Some((500, String::new())));
    let run = run_catalogued(&ollama_args(dir.path(), "glm-5.3:cloud"), &fake.base);
    let names: Vec<String> = [
        "gemma4:31b-cloud",
        "qwen3:0.6b",
        "nemotron-3-ultra:cloud",
        "glm-5.3:cloud",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(run.offers.last(), Some(&names), "{:?}", run.offers);
    let seen = fake.seen();
    assert!(seen.contains(&format!("GET {CATALOGUE_PATH}")), "{seen:?}");
    assert!(seen.contains(&"POST /api/show".to_string()), "{seen:?}");
    assert!(
        !seen.iter().any(|r| r == "POST /api/generate"),
        "a cloud-tagged model was loaded locally: {seen:?}"
    );
    assert_eq!(run.thread_params["model"], "glm-5.3:cloud");
}

/// Each message sent to `gemma4:e4b` produced a warning that model metadata was missing
/// and Codex was using fallback metadata, which could degrade performance and cause
/// issues. The session must give Codex a catalog naming exactly the offered models to
/// prevent that repeated warning.
#[test]
fn an_ollama_session_names_a_catalog_listing_every_offered_model() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with_catalogue(Some((200, CATALOGUE.into())));
    let args = ollama_args(dir.path(), "qwen3:0.6b");
    let run = run_catalogued(&args, &fake.base);
    let path = run.catalog_flag().expect("the argv names a catalog");
    assert_eq!(
        std::path::Path::new(&path),
        super::super::catalog::catalog_path(dir.path(), "tunel-abcd")
    );
    let at = run
        .argv
        .iter()
        .position(|a| a == "model_provider=ollama")
        .unwrap();
    // The call to `catalog_flag` above already parsed the value as a TOML
    // string.
    assert!(
        run.argv[at + 2].starts_with("model_catalog_json="),
        "the catalog flag is not right after the provider: {:?}",
        run.argv
    );
    let catalog: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("the catalog was written"))
            .unwrap();
    let slugs: Vec<String> = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["slug"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(Some(&slugs), run.offers.last(), "{:?}", run.offers);
    assert_eq!(slugs.len(), 4);
}

/// When the catalog cannot be written, the only loss is the metadata
/// warning it would have prevented. The argv names no missing file, and the
/// thread starts.
#[test]
fn a_catalog_that_cannot_be_written_leaves_the_flag_off_and_the_session_starts() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with_catalogue(Some((200, CATALOGUE.into())));
    let args = ollama_args(dir.path(), "qwen3:0.6b");
    let missing = dir.path().join("no-such-directory");
    let run = run_with(
        &args,
        &fake.base,
        Some(&format!("{}{CATALOGUE_PATH}", fake.base)),
        tunel_cp::ollama::LIMITS,
        &missing,
    );
    assert_eq!(run.catalog_flag(), None, "{:?}", run.argv);
    assert!(run.methods.iter().any(|m| m == "thread/start"));
    assert_eq!(run.offers.last().map(Vec::len), Some(4), "{:?}", run.offers);
}

/// A cloud model's window is read from `/api/show`, and the model is never
/// loaded locally. The cloud classification comes from Ollama's `/api/tags`
/// listing of the chosen name.
#[test]
fn a_resident_on_a_cloud_model_reads_its_window_without_loading_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start(|_, path| match path {
        "/api/tags" => Some((200, TAGS.to_string())),
        "/api/show" => Some((
            200,
            r#"{"model_info":{"nemotron.context_length":262144}}"#.into(),
        )),
        _ => Some((404, String::new())),
    });
    let run = run(
        &ollama_args(dir.path(), "nemotron-3-ultra:cloud"),
        &fake.base,
    );
    assert_eq!(
        tail(&run.argv_without_catalog(), 4),
        [
            "-c",
            "model_provider=ollama",
            "-c",
            "model_context_window=262144"
        ]
    );
    assert_eq!(fake.seen(), ["GET /api/tags", "POST /api/show"]);
}

/// With nothing listening at Ollama's address, the thread still starts with
/// the provider override and no window. The offer is empty, which the phone
/// reads as "no list".
#[test]
fn a_resident_whose_ollama_is_down_still_starts_with_an_empty_offer() {
    let dir = tempfile::tempdir().unwrap();
    let refused = proto::testing::RefusedAddr::new();
    let base = refused.url();
    let run = run(&ollama_args(dir.path(), "qwen3:0.6b"), &base);
    assert_eq!(tail(&run.argv, 2), ["-c", "model_provider=ollama"]);
    assert!(!run.argv.iter().any(|a| a.contains("model_context_window")));
    assert!(!run.methods.iter().any(|m| m == "model/list"));
    assert!(run.methods.iter().any(|m| m == "thread/start"));
    assert!(
        run.offers.iter().all(Vec::is_empty),
        "an offer appeared with Ollama down: {:?}",
        run.offers
    );
}

/// A load that never finishes delays the start by at most the load
/// deadline, and the thread starts without a window. The test passes a
/// small deadline, so it takes milliseconds rather than
/// `OLLAMA_LOAD_TIMEOUT`.
///
/// Mutation: in `ask_ollama`, read the window with
/// `served_window(base, .., service_length)` (production's limits). Run: the start takes
/// the full load deadline and the elapsed assertion fails.
#[test]
fn a_load_ollama_never_answers_does_not_hold_the_thread_back() {
    let limits = tunel_cp::ollama::Limits {
        timeout: Duration::from_millis(500),
        load_timeout: Duration::from_millis(300),
    };
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start(|_, path| match path {
        "/api/tags" => Some((200, TAGS.to_string())),
        "/api/ps" => Some((200, r#"{"models":[]}"#.into())),
        "/api/generate" => None,
        _ => Some((404, String::new())),
    });
    let began = Instant::now();
    let run = run_limited(&ollama_args(dir.path(), "qwen3:0.6b"), &fake.base, limits);
    let took = began.elapsed();
    let run = Run {
        argv: run.argv_without_catalog(),
        ..run
    };
    // The elapsed time is well under production's load deadline, so the
    // injected deadline bounded the wait.
    assert!(took < OLLAMA_LOAD_TIMEOUT / 2, "the start took {took:?}");
    assert!(!run.argv.iter().any(|a| a.contains("model_context_window")));
    assert!(run.methods.iter().any(|m| m == "thread/start"));
    assert_eq!(tail(&run.argv, 2), ["-c", "model_provider=ollama"]);
}

/// A cold load can outlast its deadline, so a local model's window comes
/// from the service's `OLLAMA_CONTEXT_LENGTH` and the model's settings
/// before anything is loaded. The fake refuses a load outright: a start that
/// still tried one would get no window.
#[test]
fn a_local_window_known_from_the_service_reaches_codex_without_a_load() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start(|_, path| match path {
        "/api/tags" => Some((200, TAGS.to_string())),
        "/api/ps" => Some((200, r#"{"models":[]}"#.into())),
        "/api/show" => Some((
            200,
            r#"{"parameters":"top_k 20","model_info":{"qwen3.context_length":40960}}"#.into(),
        )),
        "/api/generate" => Some((500, String::new())),
        _ => Some((404, String::new())),
    });
    let run = run_with_service_length(&ollama_args(dir.path(), "qwen3:0.6b"), &fake.base, 32768);
    assert!(
        run.argv.iter().any(|a| a == "model_context_window=32768"),
        "argv: {:?}",
        run.argv
    );
    assert!(run.methods.iter().any(|m| m == "thread/start"));
}

/// The control case: the same fixture with a resident not on Ollama. The
/// shim sends `model/list`, its answer is the offer, and no request reaches
/// Ollama.
#[test]
fn a_resident_not_on_ollama_still_asks_codex_for_its_list() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start(|_, _| Some((200, TAGS.to_string())));
    let mut args = ollama_args(dir.path(), "gpt-5.5");
    args.provider = None;
    let run = run(&args, &fake.base);
    assert!(run.methods.iter().any(|m| m == "model/list"));
    assert_eq!(
        run.offers.last(),
        Some(&vec!["gpt-fake-from-model-list".to_string()])
    );
    assert!(!run.argv.iter().any(|a| a.contains("model_provider")));
    assert!(
        !run.argv.iter().any(|a| a.contains("model_catalog_json")),
        "a resident not on Ollama was given a catalog: {:?}",
        run.argv
    );
    assert!(fake.seen().is_empty(), "{:?}", fake.seen());
}

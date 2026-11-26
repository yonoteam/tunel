//! Integration tests for root requests: a resident's `root` verb held on a
//! real `stage.sock`, the card published on a real `card.sock`, the phone's
//! signed answer verified against the updater's own record, and the command
//! handed to a fake `RootRunner` (no test starts a real unit). Each test's
//! doc comment states the rule it holds and the mutation that broke it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

use proto::testing::{wait_async, window_async, WAIT};
use proto::update::{
    deploy_inner_string, root_inner_string, DeployOutcome, RootCard, RootOutcome, RootResult,
    TunToUpdater, UpdaterToTun, ROOT_CARD_MAX_BYTES,
};
use tunel_updated::card::CardConfig;
use tunel_updated::root::{PeerSession, RootConfig, RootRunner, RootSlot, RunOutput, Spawner};
use tunel_updated::stage::StageConfig;
use tunel_updated::store::{LogEvent, StagedMeta, Store, WatchdogPhase, WatchdogState};
use tunel_updated::watchdog::{Restarter, SystemClock};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

// ------------------------------------------------------------------ fakes

/// Replaces `systemd-run`: records every call and returns `active()` from a
/// flag. When built with [`FakeRunner::holding`], `run` blocks until the test
/// releases it.
struct FakeRunner {
    calls: Mutex<Vec<(Vec<String>, String)>>,
    active: AtomicBool,
    /// How many times `active()` was called.
    active_calls: AtomicUsize,
    /// When set, `run` reports that the run could not start.
    fail_run: AtomicBool,
    timed_out: AtomicBool,
    hold: Option<Hold>,
}

/// A holding runner sends on the first channel when `run` starts, then
/// receives on the second before returning.
type Hold = (Mutex<mpsc::Sender<()>>, Mutex<mpsc::Receiver<()>>);

impl FakeRunner {
    fn new() -> Self {
        Self {
            calls: Mutex::default(),
            active: AtomicBool::new(false),
            active_calls: AtomicUsize::new(0),
            fail_run: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            hold: None,
        }
    }

    /// A runner whose `run` reports on `started` and then waits for a send
    /// on the returned release channel.
    fn holding() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let runner = Self {
            calls: Mutex::default(),
            active: AtomicBool::new(false),
            active_calls: AtomicUsize::new(0),
            fail_run: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            hold: Some((Mutex::new(started_tx), Mutex::new(release_rx))),
        };
        (runner, started_rx, release_tx)
    }

    fn calls(&self) -> Vec<(Vec<String>, String)> {
        self.calls.lock().unwrap().clone()
    }
}

impl RootRunner for FakeRunner {
    fn run(&self, argv: &[String], cwd: &str, _limit: Duration) -> anyhow::Result<RunOutput> {
        if self.fail_run.load(Ordering::SeqCst) {
            anyhow::bail!("could not start systemd-run: no such file");
        }
        self.calls
            .lock()
            .unwrap()
            .push((argv.to_vec(), cwd.to_string()));
        if let Some((started, release)) = &self.hold {
            let _ = started.lock().unwrap().send(());
            let _ = release.lock().unwrap().recv();
        }
        Ok(RunOutput {
            exit_code: Some(3),
            stdout: b"out \xff bytes".to_vec(),
            stderr: b"err".to_vec(),
            truncated: false,
            timed_out: self.timed_out.load(Ordering::SeqCst),
        })
    }

    fn active(&self) -> bool {
        self.active_calls.fetch_add(1, Ordering::SeqCst);
        self.active.load(Ordering::SeqCst)
    }
}

/// Returns the same `model_id`, or no resident, for every connection.
struct FakeSession(Option<String>);

impl PeerSession for FakeSession {
    fn model_id(&self, _stream: &std::os::unix::net::UnixStream) -> Option<String> {
        self.0.clone()
    }
}

#[derive(Default)]
struct FakeRestarter;

impl Restarter for FakeRestarter {
    fn restart(&self, _label: &str, _command: &[String], _limit: Duration) -> anyhow::Result<()> {
        Ok(())
    }
    fn manager_answers(&self) -> bool {
        true
    }
}

// ------------------------------------------------------------------ stack

struct Stack {
    store: Arc<Store>,
    gate: Arc<Mutex<()>>,
    root: Arc<RootSlot>,
    runner: Arc<FakeRunner>,
    stage: PathBuf,
    card: PathBuf,
    _dirs: Vec<tempfile::TempDir>,
}

struct Options {
    runner: FakeRunner,
    session: Option<String>,
    expiry_ms: u64,
    stage: StageConfig,
    pin: Option<SigningKey>,
    spawner: Spawner,
    gate_retry: Duration,
    register_interval: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            runner: FakeRunner::new(),
            session: Some("res-1".to_string()),
            expiry_ms: 15 * 60 * 1000,
            stage: StageConfig::default(),
            pin: None,
            spawner: tunel_updated::root::spawn_root_thread,
            gate_retry: Duration::from_millis(100),
            register_interval: Duration::ZERO,
        }
    }
}

fn pin_signer(store: &Store, key: &SigningKey) -> String {
    let fingerprint = store
        .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
        .unwrap();
    store.promote_candidate(&fingerprint).unwrap();
    fingerprint
}

async fn start(options: Options) -> Stack {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("store")).unwrap());
    if let Some(key) = &options.pin {
        pin_signer(&store, key);
    }
    let runner = Arc::new(options.runner);
    let root = Arc::new(RootSlot::new(
        Arc::clone(&store),
        Arc::clone(&runner) as Arc<dyn RootRunner>,
        RootConfig {
            expiry_ms: options.expiry_ms,
            session: Arc::new(FakeSession(options.session)),
            spawner: options.spawner,
            gate_retry: options.gate_retry,
            register_min_interval: options.register_interval,
            ..RootConfig::default()
        },
    ));
    let gate = Arc::new(Mutex::new(()));
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let card_config = CardConfig {
        poll_interval: Duration::from_millis(50),
        response_min_interval: Duration::from_millis(0),
        response_now: Arc::new(std::time::Instant::now),
        max_line_bytes: 64 * 1024,
        bin_dir: bin_dir.path().to_path_buf(),
        pwa_dir: pwa_dir.path().to_path_buf(),
        clock: Arc::new(SystemClock),
        restarter: Arc::new(FakeRestarter),
        operator: tunel_updated::install::Operator::parse("alice").unwrap(),
    };
    let stage = dir.path().join("stage.sock");
    let card = dir.path().join("card.sock");
    let stage_listener = tokio::net::UnixListener::bind(&stage).unwrap();
    let card_listener = tokio::net::UnixListener::bind(&card).unwrap();
    tokio::spawn(tunel_updated::stage::serve_stage_with_config_and_gate(
        Arc::clone(&store),
        stage_listener,
        options.stage,
        Arc::clone(&gate),
        Arc::clone(&root),
    ));
    tokio::spawn(tunel_updated::card::serve_card_with_config_and_gate(
        Arc::clone(&store),
        card_listener,
        card_config,
        Arc::clone(&gate),
        Arc::clone(&root),
    ));
    Stack {
        store,
        gate,
        root,
        runner,
        stage,
        card,
        _dirs: vec![dir, bin_dir, pwa_dir],
    }
}

// --------------------------------------------------------------- clients

/// A resident's `tunel-resident sudo`: one header line, then the connection
/// is held open, write half included, until the answer line.
struct Asker {
    reader: BufReader<OwnedReadHalf>,
    writer: Option<OwnedWriteHalf>,
}

impl Asker {
    async fn ask(stage: &Path, argv: &[&str], cwd: &str) -> Self {
        let header = json!({"verb": "root", "argv": argv, "cwd": cwd});
        Self::send_line(stage, &header.to_string()).await
    }

    async fn send_line(stage: &Path, line: &str) -> Self {
        let stream = UnixStream::connect(stage).await.unwrap();
        let (r, mut w) = stream.into_split();
        w.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        w.flush().await.unwrap();
        Self {
            reader: BufReader::new(r),
            writer: Some(w),
        }
    }

    /// The answer line, within [`WAIT`].
    async fn answer(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(WAIT, self.reader.read_line(&mut line))
            .await
            .expect("no answer line arrived")
            .unwrap();
        assert!(n > 0, "the connection closed without an answer");
        serde_json::from_str(line.trim()).unwrap()
    }
}

/// `tunneld`'s side of `card.sock`.
struct Card {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Card {
    async fn connect(path: &Path) -> Self {
        let (r, w) = UnixStream::connect(path).await.unwrap().into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
        }
    }

    async fn send(&mut self, frame: &TunToUpdater) {
        let mut line = serde_json::to_string(frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn recv(&mut self) -> Option<UpdaterToTun> {
        let mut line = String::new();
        match tokio::time::timeout(WAIT, self.reader.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(line.trim()).unwrap()),
            _ => None,
        }
    }

    async fn root_card(&mut self) -> RootCard {
        loop {
            match self.recv().await.expect("a root card") {
                UpdaterToTun::RootCard(card) => return card,
                _ => continue,
            }
        }
    }

    /// The next result that ends a request. It skips the `running` result
    /// every approval publishes first, which `next_root_result` returns.
    async fn root_result(&mut self) -> RootResult {
        loop {
            let result = self.next_root_result().await;
            if result.outcome != RootOutcome::Running {
                return result;
            }
        }
    }

    /// The next root result of any kind, `running` included.
    async fn next_root_result(&mut self) -> RootResult {
        loop {
            match self.recv().await.expect("a root result") {
                UpdaterToTun::RootResult(result) => return result,
                _ => continue,
            }
        }
    }

    async fn respond(&mut self, payload: Value) {
        self.send(&TunToUpdater::RootResponse {
            device_id: "phone-1".to_string(),
            payload,
        })
        .await;
    }
}

fn now_ms() -> u64 {
    proto::frame::now_ms()
}

fn approval(card: &RootCard, key: &SigningKey) -> Value {
    signed_approval(&card.request_id, &card.argv, &card.cwd, key)
}

fn signed_approval(request_id: &str, argv: &[String], cwd: &str, key: &SigningKey) -> Value {
    let sig = key.sign(root_inner_string(request_id, argv, cwd).as_bytes());
    approval_with_sig(request_id, &B64.encode(sig.to_bytes()))
}

fn approval_with_sig(request_id: &str, sig: &str) -> Value {
    json!({
        "action": "root_response",
        "request_id": request_id,
        "decision": "approve",
        "root_sig": sig,
        "nonce": format!("n-{}", rand::random::<u64>()),
        "issued_at": now_ms(),
    })
}

fn decline(request_id: &str) -> Value {
    json!({
        "action": "root_response",
        "request_id": request_id,
        "decision": "decline",
        "nonce": "n-decline",
        "issued_at": now_ms(),
    })
}

fn key() -> SigningKey {
    SigningKey::generate(&mut rand::rngs::OsRng)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn root_log(store: &Store) -> Vec<LogEvent> {
    store
        .log_entries()
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .filter(|e| format!("{e:?}").starts_with("Root"))
        .collect()
}

// --------------------------------------------------------------- register

/// Rule: a caller that is not in a `resident-*.service` unit is refused at
/// once, and no card is published.
///
/// Mutation: in the stage `root` handler, skip the session check (use
/// `None` as the model id and go on). Run: the asker is held instead of
/// answered, and `answer` panics waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_outside_a_resident_is_refused() {
    let stack = start(Options {
        session: None,
        ..Options::default()
    })
    .await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let answer = asker.answer().await;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(answer["error"], "Only a resident session can ask for root.");
    assert!(stack.root.pending_card().is_none());
}

/// Rule: an empty argument list, or a folder that is not absolute, is
/// refused with one sentence.
///
/// Mutation: drop the `is_absolute` check. Run: the relative-folder asker
/// is held instead of answered and `answer` panics.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_command_or_a_relative_folder_is_refused() {
    let stack = start(Options::default()).await;
    for (argv, cwd) in [
        (vec![], "/"),
        (vec!["id"], "relative/dir"),
        (vec!["id"], ""),
    ] {
        let mut asker = Asker::ask(&stack.stage, &argv, cwd).await;
        let answer = asker.answer().await;
        assert_eq!(answer["outcome"], "refused", "{argv:?} in {cwd:?}");
        assert_eq!(answer["error"], "The command or its folder is missing.");
    }
    let mut asker = Asker::send_line(&stack.stage, r#"{"verb":"root","cwd":"/"}"#).await;
    assert_eq!(asker.answer().await["outcome"], "refused");
    assert!(stack.root.pending_card().is_none());
}

/// Rule: a command whose card would not fit `ROOT_CARD_MAX_BYTES` is
/// refused whole, never shortened.
///
/// Mutation: drop the `fits()` check. Run: the asker is held and `answer`
/// panics.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_too_long_for_the_card_is_refused() {
    let stack = start(Options::default()).await;
    let long = "x".repeat(ROOT_CARD_MAX_BYTES);
    let mut asker = Asker::ask(&stack.stage, &["echo", &long], "/").await;
    let answer = asker.answer().await;
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(
        answer["error"],
        "The command is too long to show on the phone."
    );
}

/// Rule: a `root` header may be longer than the 256-byte `stage`/`cancel`
/// cap, and those two verbs keep their cap.
///
/// Mutation: drop the per-verb 256-byte check in `read_header`. Run: the
/// long `cancel` header is refused for naming no pending stage instead, and
/// the error assertion fails. Second mutation: apply 256 to every verb. Run:
/// the long root header is refused and no card arrives.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_root_header_may_exceed_256_bytes() {
    let stack = start(Options::default()).await;
    let mut card = Card::connect(&stack.card).await;
    let long_arg = "a".repeat(1000);
    let _asker = Asker::ask(&stack.stage, &["echo", &long_arg], "/").await;
    assert_eq!(card.root_card().await.argv[1], long_arg);

    let cancel = format!(r#"{{"verb":"cancel","request_id":"{}"}}"#, "b".repeat(300));
    let mut other = Asker::send_line(&stack.stage, &cancel).await;
    let answer = other.answer().await;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"], "header line exceeds 256 bytes");
}

/// Rule: one card at a time. A second request while one is on the phone is
/// `busy`, and the first is untouched.
///
/// Mutation: in `RootSlot::register`, do not refuse a non-empty slot. Run:
/// the second asker is held and `answer` panics.
#[tokio::test(flavor = "multi_thread")]
async fn busy_while_pending() {
    let stack = start(Options::default()).await;
    let mut card = Card::connect(&stack.card).await;
    let _first = Asker::ask(&stack.stage, &["id"], "/").await;
    let first = card.root_card().await;
    let mut second = Asker::ask(&stack.stage, &["whoami"], "/").await;
    let answer = second.answer().await;
    assert_eq!(answer["outcome"], "busy");
    assert_eq!(
        stack.root.pending_card().unwrap().request_id,
        first.request_id
    );
}

/// Rule: a request while a command is running is `busy`.
///
/// Mutation: let `register` accept a `Running` slot. Run: the asker is held.
#[tokio::test(flavor = "multi_thread")]
async fn busy_while_running() {
    let k = key();
    let (runner, started, release) = FakeRunner::holding();
    let stack = start(Options {
        runner,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let _first = Asker::ask(&stack.stage, &["id"], "/").await;
    let first = card.root_card().await;
    card.respond(approval(&first, &k)).await;
    tokio::task::spawn_blocking(move || started.recv().unwrap())
        .await
        .unwrap();
    let mut second = Asker::ask(&stack.stage, &["whoami"], "/").await;
    assert_eq!(second.answer().await["outcome"], "busy");
    release.send(()).unwrap();
}

/// Rule: an updater that starts while `tunel-root-command.service` is
/// active treats the slot as running (busy for requests, refused for
/// installs), and its sweep frees the slot once the unit has ended.
///
/// Mutation: in `RootSlot::sweep`, never move a startup-running slot to
/// empty. Run: the second asker is still answered `busy` and the final
/// assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn busy_while_the_unit_is_active_at_startup_until_the_sweep_sees_it_end() {
    let runner = FakeRunner::new();
    runner.active.store(true, Ordering::SeqCst);
    let stack = start(Options {
        runner,
        stage: StageConfig {
            sweep_interval: Duration::from_millis(20),
            ..StageConfig::default()
        },
        ..Options::default()
    })
    .await;
    assert!(stack.root.blocks_install());
    let mut first = Asker::ask(&stack.stage, &["id"], "/").await;
    assert_eq!(first.answer().await["outcome"], "busy");

    // The slot's state, not the unit's, makes a request busy. After the unit
    // stops reading active, only the sweep clears the slot.
    stack.runner.active.store(false, Ordering::SeqCst);
    let root = Arc::clone(&stack.root);
    wait_async("the sweep frees the startup-running slot", || {
        let root = Arc::clone(&root);
        async move { Ok((!root.blocks_install()).then_some(())) }
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let _second = Asker::ask(&stack.stage, &["id"], "/").await;
    card.root_card().await;
}

/// Rule: a slot that started while the unit was active stays held, for
/// requests and for installs, even once the unit reads inactive, until a
/// sweep frees it.
///
/// Mutation: in `RootSlot::new`, start empty whatever `active()` says. Run:
/// `blocks_install` is false after the unit ends and the first assertion
/// fails.
#[test]
fn the_slot_found_running_at_startup_holds_until_a_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let runner = Arc::new(FakeRunner::new());
    runner.active.store(true, Ordering::SeqCst);
    let slot = RootSlot::new(
        store,
        Arc::clone(&runner) as Arc<dyn RootRunner>,
        RootConfig {
            session: Arc::new(FakeSession(None)),
            ..RootConfig::default()
        },
    );
    runner.active.store(false, Ordering::SeqCst);
    assert!(slot.blocks_install());
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let record = tunel_updated::root::PendingRoot {
        request_id: "r1".to_string(),
        argv: strings(&["id"]),
        cwd: "/".to_string(),
        model_id: None,
        requested_at: 0,
        expires_at: 0,
    };
    assert!(slot.register(record.clone(), ours).is_err());
    slot.sweep();
    assert!(!slot.blocks_install());
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(slot.register(record, ours).is_ok());
}

// --------------------------------------------------------------- liveness

/// Rule: a caller that hangs up withdraws its card: `Withdrawn` is
/// published, a later approval is refused, and nothing runs.
///
/// Mutation: in the stage wait loop, never check for a hang-up. Run: no
/// `Withdrawn` arrives and `root_result` panics.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_hanging_up_withdraws_the_card_and_nothing_runs() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    drop(asker);
    let result = card.root_result().await;
    assert_eq!(result.outcome, RootOutcome::Withdrawn);
    assert_eq!(result.request_id, pending.request_id);

    card.respond(approval(&pending, &k)).await;
    let refused = card.root_result().await;
    assert_eq!(refused.outcome, RootOutcome::Refused);
    assert!(stack.runner.calls().is_empty());
    // A withdrawal is not an operator decision, so it goes to tracing and
    // not to log.jsonl. Only the refused approval is recorded.
    assert_eq!(root_log(&stack.store), vec![LogEvent::RootRefused]);
}

/// Rule: a half-closed caller (write side shut, read side open) reads as a
/// hang-up. The shipped client never half-closes, so this is the only way a
/// live client could withdraw itself without closing.
///
/// Mutation: poll only for `POLLHUP`, not `POLLRDHUP`. Run: the half-close
/// is not detected and no `Withdrawn` arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_closed_caller_is_a_hang_up() {
    let stack = start(Options::default()).await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    card.root_card().await;
    let mut writer = asker.writer.take().unwrap();
    writer.shutdown().await.unwrap();
    assert_eq!(card.root_result().await.outcome, RootOutcome::Withdrawn);
}

/// Rule: a live caller that sends nothing more is not a hang-up, however
/// long past the stage socket's read timeout and connection deadline it
/// waits.
///
/// Mutation: keep the stage connection deadline on a `root` connection
/// (withdraw once it passes). Run: the approval is refused instead of run.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_timeout_on_a_live_caller_is_not_a_hang_up() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        stage: StageConfig {
            io_timeout: Duration::from_millis(30),
            connection_deadline: Duration::from_millis(60),
            ..StageConfig::default()
        },
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    window_async(
        Duration::from_millis(300),
        "several read timeouts and the connection deadline pass",
    )
    .await;
    assert!(stack.root.pending_card().is_some());
    card.respond(approval(&pending, &k)).await;
    assert_eq!(asker.answer().await["outcome"], "ran");
}

// --------------------------------------------------------------- approval

/// Rule: a valid approval runs exactly the recorded argv and folder, once;
/// the caller gets `ran` with the exit status and the output; `Ran` is
/// published; the slot is empty afterwards.
///
/// Mutation: hand the runner only the first argument of the record. Run:
/// the `calls` assertion fails. Second mutation: in `RootSlot::finish`, do
/// not publish. Run: `root_result` panics waiting for `Ran`.
#[tokio::test(flavor = "multi_thread")]
async fn a_valid_approval_runs_exactly_the_recorded_command_once() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let argv = ["sh", "-c", "echo $HOME ${X} %h", "", "a b\"c"];
    let mut asker = Asker::ask(&stack.stage, &argv, "/srv/a dir").await;
    let pending = card.root_card().await;
    assert_eq!(pending.argv, strings(&argv));
    assert_eq!(pending.cwd, "/srv/a dir");
    assert_eq!(pending.model_id.as_deref(), Some("res-1"));

    card.respond(approval(&pending, &k)).await;
    let answer = asker.answer().await;
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["outcome"], "ran");
    assert_eq!(answer["exit_code"], 3);
    assert_eq!(
        B64.decode(answer["stdout_b64"].as_str().unwrap()).unwrap(),
        b"out \xff bytes"
    );
    assert_eq!(
        B64.decode(answer["stderr_b64"].as_str().unwrap()).unwrap(),
        b"err"
    );
    assert_eq!(answer["truncated"], false);
    assert_eq!(answer["timed_out"], false);

    let running = card.next_root_result().await;
    assert_eq!(running.outcome, RootOutcome::Running);
    let result = card.next_root_result().await;
    assert_eq!(result.outcome, RootOutcome::Ran);
    assert_eq!(result.exit_code, Some(3));
    assert_eq!(
        stack.runner.calls(),
        vec![(strings(&argv), "/srv/a dir".to_string())]
    );
    assert!(stack.root.pending_card().is_none());
    assert!(!stack.root.blocks_install());
    assert_eq!(root_log(&stack.store), vec![LogEvent::RootRan]);
}

/// Rule: the signature is checked over the updater's own record. One made
/// over a different argument list or folder is refused, nothing runs, and
/// the refusal ends the request: the resident is told the same sentence
/// and the card is gone. A payload that tries to carry its own
/// `argv`/`cwd` is refused before any signature is read (the signed action
/// admits no unknown field), and that refusal ends the request too.
///
/// Mutation: in `verify_root`, skip the `any_signer_verifies` check. Run:
/// the first forged approval is accepted and the runner is called.
#[tokio::test(flavor = "multi_thread")]
async fn a_signature_over_a_different_argv_or_cwd_is_refused() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;

    for (argv, cwd) in [
        (strings(&["apt-get", "install", "y"]), "/".to_string()),
        (strings(&["apt-get", "install", "x"]), "/root".to_string()),
    ] {
        let mut asker = Asker::ask(&stack.stage, &["apt-get", "install", "x"], "/").await;
        let pending = card.root_card().await;
        let forged = signed_approval(&pending.request_id, &argv, &cwd, &k);
        card.respond(forged.clone()).await;
        let refused = card.root_result().await;
        assert_eq!(refused.outcome, RootOutcome::Refused);
        assert_eq!(
            refused.message,
            "Not run: this device's deploy key is not trusted."
        );
        let answer = asker.answer().await;
        assert_eq!(answer["outcome"], "refused");
        assert_eq!(
            answer["error"],
            "Not run: this device's deploy key is not trusted."
        );
        assert!(stack.root.pending_card().is_none());

        let mut asker = Asker::ask(&stack.stage, &["apt-get", "install", "x"], "/").await;
        let pending = card.root_card().await;
        let mut carrying = signed_approval(&pending.request_id, &argv, &cwd, &k);
        carrying["argv"] = json!(argv);
        carrying["cwd"] = json!(cwd);
        card.respond(carrying).await;
        let refused = card.root_result().await;
        assert_eq!(refused.outcome, RootOutcome::Refused);
        assert_eq!(refused.message, "Not run: the approval could not be read.");
        assert_eq!(asker.answer().await["outcome"], "refused");
        assert!(stack.root.pending_card().is_none());
    }
    assert!(stack.runner.calls().is_empty());
}

/// Rule: a deploy inner signature can never approve a root command, even
/// for the same request id.
///
/// Mutation: in `verify_root`, also accept a signature over
/// `deploy_inner_string(id, "", 0)`. Run: the runner is called.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_inner_signature_for_the_same_id_is_refused() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let _asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let sig = k.sign(deploy_inner_string(&pending.request_id, "", 0).as_bytes());
    card.respond(approval_with_sig(
        &pending.request_id,
        &B64.encode(sig.to_bytes()),
    ))
    .await;
    let refused = card.root_result().await;
    assert_eq!(refused.outcome, RootOutcome::Refused);
    assert_eq!(
        refused.message,
        "Not run: this device's deploy key is not trusted."
    );
    assert!(stack.runner.calls().is_empty());
    assert!(root_log(&stack.store).contains(&LogEvent::RootRefused));
}

/// Rule: an approval is single-use. The same signed approval sent again
/// after the command ran is refused and nothing runs a second time.
///
/// The mechanism, taking an id at most once, is mutation-tested in
/// `root::tests::an_id_is_taken_at_most_once`. Here the slot is already
/// empty when the replay arrives, so no mutation of the used-id set alone
/// makes this test fail. It checks the behaviour end to end.
#[tokio::test(flavor = "multi_thread")]
async fn a_reused_id_is_refused() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let signed = approval(&pending, &k);
    card.respond(signed.clone()).await;
    assert_eq!(asker.answer().await["outcome"], "ran");
    assert_eq!(card.root_result().await.outcome, RootOutcome::Ran);
    card.respond(signed).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Refused);
    assert_eq!(stack.runner.calls().len(), 1);
}

/// Rule: two approvals racing on two connections run the command once.
///
/// Mutation: make `RootSlot::take_running` return `Running` without moving
/// the slot or marking the id used. Run: both approvals run and the final
/// count is two (or the wait for a refusal expires).
#[tokio::test(flavor = "multi_thread")]
async fn two_racing_approvals_run_exactly_once() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut a = Card::connect(&stack.card).await;
    let mut b = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = a.root_card().await;
    b.root_card().await;
    let (pa, pb) = (approval(&pending, &k), approval(&pending, &k));
    tokio::join!(a.respond(pa), b.respond(pb));
    assert_eq!(asker.answer().await["outcome"], "ran");
    let runner = Arc::clone(&stack.runner);
    wait_async("both approvals have been answered", || {
        let store = Arc::clone(&stack.store);
        async move {
            let log = root_log(&store);
            Ok(
                (log.contains(&LogEvent::RootRan) && log.contains(&LogEvent::RootRefused))
                    .then_some(()),
            )
        }
    })
    .await;
    assert_eq!(runner.calls().len(), 1);
}

/// Rule: an approval that waited past the card's expiry is not run, and a
/// card nobody answers expires on its own: `Expired` is published, the
/// caller is answered `expired`, and `log.jsonl` is left unchanged, since
/// no operator acted.
///
/// Mutation: in the stage wait loop, drop the expiry check. Run: no
/// `Expired` arrives and `root_result` panics. Second mutation: append a log
/// line for an expiry in `end_pending`. Run: the log assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn expiry_while_pending_publishes_expired() {
    let k = key();
    let stack = start(Options {
        expiry_ms: 200,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Expired);
    assert_eq!(asker.answer().await["outcome"], "expired");
    // Nobody acted on the phone, so nothing reaches log.jsonl: an expiry
    // goes to tracing, like a request or a withdrawal.
    assert!(
        stack.store.log_entries().unwrap().is_empty(),
        "an expiry wrote to log.jsonl: {:?}",
        root_log(&stack.store)
    );
    card.respond(approval(&pending, &k)).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Refused);
    assert!(stack.runner.calls().is_empty());
    // The refused approval followed an operator action and is recorded.
    assert_eq!(root_log(&stack.store), vec![LogEvent::RootRefused]);
}

/// Rule: a decline publishes `Declined`, answers the caller `declined`, and
/// runs nothing.
///
/// Mutation: make the decline arm fall through to the approval path. Run:
/// the decline (no signature) is refused, not declined.
#[tokio::test(flavor = "multi_thread")]
async fn a_decline_publishes_declined_and_runs_nothing() {
    let stack = start(Options::default()).await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    card.respond(decline(&pending.request_id)).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Declined);
    let answer = asker.answer().await;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["outcome"], "declined");
    assert!(stack.runner.calls().is_empty());
    assert!(stack.root.pending_card().is_none());
}

/// Rule: `untrust` takes a key's authority away. A root approval signed by
/// a key removed after the card appeared is refused.
///
/// Mutation: make `Store::untrust_signer` a no-op. Run: the approval runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_untrusted_key_cannot_approve() {
    let k = key();
    let stack = start(Options::default()).await;
    let fingerprint = pin_signer(&stack.store, &k);
    let mut card = Card::connect(&stack.card).await;
    let _asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    stack.store.untrust_signer(&fingerprint).unwrap();
    card.respond(approval(&pending, &k)).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Refused);
    assert!(stack.runner.calls().is_empty());
}

// ------------------------------------------------------------- exclusion

/// Holds the cross-socket gate on a thread of its own until the returned
/// sender is used or dropped.
async fn hold_gate(gate: &Arc<Mutex<()>>) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let gate = Arc::clone(gate);
    let (held_tx, held_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = gate.lock().unwrap();
        held_tx.send(()).unwrap();
        let _ = done_rx.recv();
    });
    tokio::task::spawn_blocking(move || held_rx.recv().unwrap())
        .await
        .unwrap();
    (done_tx, holder)
}

/// Rule: a gate held by something other than an install (a sweep, a
/// cancel, a commit) is tried again for a moment, then refused as busy, not
/// as a deploy. The refusal ends the request.
///
/// Mutation: refuse a busy gate with `DEPLOY_IN_PROGRESS` whatever holds
/// it. Run: the message assertion fails. Second mutation: `lock()` instead
/// of `try_lock()`. Run: no refusal arrives inside `WAIT`.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_while_the_gate_is_briefly_held_reads_busy() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let (done, holder) = hold_gate(&stack.gate).await;
    card.respond(approval(&pending, &k)).await;
    let refused = card.root_result().await;
    assert_eq!(refused.outcome, RootOutcome::Refused);
    assert_eq!(refused.message, "Not run: the updater was busy.");
    assert_eq!(
        asker.answer().await["error"],
        "Not run: the updater was busy."
    );
    assert!(stack.runner.calls().is_empty());
    assert!(stack.root.pending_card().is_none());
    done.send(()).unwrap();
    holder.join().unwrap();
}

/// Rule: a gate held while a deploy approval is being handled refuses at
/// once with `Not run: a deploy is being installed.`, and that refusal
/// ends the request: the resident is told the same sentence, the slot is
/// free, the id can no longer run, and a new request reaches the phone.
///
/// Mutation: drop the `installing` count from `deploy_in_progress`. Run: the
/// refusal reads busy and the assertion fails. Second mutation: return the
/// refusal to the asking connection alone without ending the request. Run:
/// the resident is never answered and `answer` panics.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_while_a_deploy_holds_the_gate_reads_deploy() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let (done, holder) = hold_gate(&stack.gate).await;
    let mark = stack.root.installing();
    let signed = approval(&pending, &k);
    card.respond(signed.clone()).await;
    let refused = card.root_result().await;
    assert_eq!(refused.outcome, RootOutcome::Refused);
    assert_eq!(refused.message, "Not run: a deploy is being installed.");
    let answer = asker.answer().await;
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(answer["error"], "Not run: a deploy is being installed.");
    assert!(stack.root.pending_card().is_none());
    assert!(stack.runner.calls().is_empty());
    drop(mark);
    done.send(()).unwrap();
    holder.join().unwrap();

    // The same approval, once the deploy is over, runs nothing.
    card.respond(signed).await;
    let late = card.root_result().await;
    assert_eq!(late.message, "Not run: the request is no longer waiting.");
    assert!(stack.runner.calls().is_empty());

    let _next = Asker::ask(&stack.stage, &["whoami"], "/").await;
    assert_eq!(card.root_card().await.argv, strings(&["whoami"]));
}

/// Rule: a gate released inside the retry window lets the approval through.
///
/// Mutation: refuse on the first `WouldBlock` without retrying. Run: the
/// approval is refused and the asker is never answered `ran`.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_waits_out_a_brief_hold_of_the_gate() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        gate_retry: Duration::from_millis(1500),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let (done, holder) = hold_gate(&stack.gate).await;
    card.respond(approval(&pending, &k)).await;
    window_async(
        Duration::from_millis(100),
        "the approval reaches the held gate before it is released",
    )
    .await;
    done.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(asker.answer().await["outcome"], "ran");
    assert_eq!(stack.runner.calls().len(), 1);
}

/// Rule: an approved command whose run thread cannot be started is not run
/// at all (never inline on the card reader): the slot is freed, `Refused`
/// is published, the caller is answered `refused`, and the id cannot run
/// later.
///
/// Mutation: on a spawn failure, run the command inline. Run: the runner
/// is called and the asker is answered `ran`.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_thread_that_cannot_start_runs_nothing() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        spawner: |_| Err(std::io::Error::other("no threads left")),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let signed = approval(&pending, &k);
    card.respond(signed.clone()).await;
    let answer = asker.answer().await;
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(answer["error"], "Not run: the updater could not start it.");
    let result = card.root_result().await;
    assert_eq!(result.outcome, RootOutcome::Refused);
    assert_eq!(result.message, "Not run: the updater could not start it.");
    assert!(stack.runner.calls().is_empty());
    assert!(!stack.root.blocks_install());
    card.respond(signed).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Refused);
    assert!(stack.runner.calls().is_empty());
}

/// Rule: a run whose `systemd-run` could not be started is never reported
/// as a run: the caller is answered `refused` with the could-not-start
/// sentence, `Refused` is published, the slot is free, and the log records
/// a refusal, not a run.
///
/// Mutation: in `run_and_finish`, treat a runner error as a run with no
/// exit status. Run: the caller is answered `ran` and the assertions fail.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_could_not_start_is_not_reported_as_ran() {
    let k = key();
    let runner = FakeRunner::new();
    runner.fail_run.store(true, Ordering::SeqCst);
    let stack = start(Options {
        runner,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    card.respond(approval(&pending, &k)).await;
    let answer = asker.answer().await;
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(answer["error"], "Not run: the updater could not start it.");
    let result = card.root_result().await;
    assert_eq!(result.outcome, RootOutcome::Refused);
    assert_eq!(result.message, "Not run: the updater could not start it.");
    assert!(!stack.root.blocks_install());
    assert_eq!(root_log(&stack.store), vec![LogEvent::RootRefused]);
}

/// Rule: a run stopped by its time limit says so in the caller's answer.
///
/// Mutation: always answer `timed_out: false`. Run: the assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_stopped_by_its_limit_answers_timed_out() {
    let k = key();
    let runner = FakeRunner::new();
    runner.timed_out.store(true, Ordering::SeqCst);
    let stack = start(Options {
        runner,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["sleep", "infinity"], "/").await;
    let pending = card.root_card().await;
    card.respond(approval(&pending, &k)).await;
    let answer = asker.answer().await;
    assert_eq!(answer["outcome"], "ran");
    assert_eq!(answer["timed_out"], true);
}

/// Rule: a root approval while `watchdog.json` exists is refused the same
/// way.
///
/// Mutation: drop the `watchdog_state_exists` check in `RootSlot::respond`.
/// Run: the command runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_while_watchdog_json_exists_is_refused() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let _asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    stack
        .store
        .write_watchdog_state(&awaiting_state("deploy-1", now_ms() + 600_000))
        .unwrap();
    card.respond(approval(&pending, &k)).await;
    let refused = card.root_result().await;
    assert_eq!(refused.message, "Not run: a deploy is being installed.");
    assert!(stack.runner.calls().is_empty());
}

fn awaiting_state(request_id: &str, deadline_ms: u64) -> WatchdogState {
    WatchdogState {
        request_id: request_id.to_string(),
        serial: 7,
        sha256: hex::encode([0x22; 32]),
        candidate_build: Some("tunel-shell-abcdefabcdef".to_string()),
        phase: WatchdogPhase::Awaiting,
        deadline_ms: Some(deadline_ms),
    }
}

/// A real, tar-valid bundle staged through `Store::record_stage`, as
/// `tests/card.rs` builds one.
fn stage_real_bundle(store: &Store) -> StagedMeta {
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, content: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, content).unwrap();
    };
    add("bin/tunneld", b"tunneld-root");
    add("bin/tunel-cp", b"tunel-cp-root");
    add("bin/tunel-resident", b"tunel-resident-root");
    add("pwa/app.js", b"console.log(1);");
    add("pwa/sw.js", b"const CACHE = 'tunel-shell-0123456789ab';");
    let bytes = builder.into_inner().unwrap();
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = scratch.path().join("incoming.bundle");
    std::fs::write(&bundle_path, &bytes).unwrap();
    let target = |name: &str, bytes: u64| proto::update::DeployTarget {
        name: name.to_string(),
        bytes,
    };
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    let meta = StagedMeta {
        request_id: hex::encode(raw),
        sha256,
        targets: vec![
            target("bin/tunneld", 12),
            target("bin/tunel-cp", 13),
            target("bin/tunel-resident", 19),
            target("pwa/", 16),
        ],
        staged_at: now_ms(),
        expires_at: now_ms() + 600_000,
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
    };
    store.record_stage(meta.clone(), &bundle_path).unwrap();
    meta
}

fn deploy_approval(meta: &StagedMeta, serial: u64, key: &SigningKey) -> Value {
    let sig = key.sign(deploy_inner_string(&meta.request_id, &meta.sha256, serial).as_bytes());
    json!({
        "action": "deploy",
        "request_id": meta.request_id,
        "bundle_sha256": meta.sha256,
        "serial": serial,
        "deploy_sig": B64.encode(sig.to_bytes()),
    })
}

/// Reads without a timeout, because an install that writes to disk can take
/// longer than [`WAIT`]. The nextest timeout bounds a hang.
async fn deploy_result(card: &mut Card) -> proto::update::DeployResult {
    loop {
        let mut line = String::new();
        let n = card
            .reader
            .read_line(&mut line)
            .await
            .expect("reading a deploy result");
        assert!(n > 0, "card connection closed before a deploy result");
        let frame = serde_json::from_str(line.trim())
            .unwrap_or_else(|error| panic!("decoding a deploy result: {error}; line: {line:?}"));
        match frame {
            UpdaterToTun::Result(result) => return result,
            _ => continue,
        }
    }
}

/// Rule: a deploy approval while `tunel-root-command.service` is active is
/// refused, without consuming the stage, so it can be approved later.
///
/// Mutation: drop the `blocks_install` check in `card::run_response`. Run:
/// the deploy installs and the result is `awaiting_commit`.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_approval_while_the_unit_is_active_is_refused() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let meta = stage_real_bundle(&stack.store);
    stack.runner.active.store(true, Ordering::SeqCst);
    let mut card = Card::connect(&stack.card).await;
    let serial = stack.store.peek_next_serial().unwrap();
    card.send(&TunToUpdater::Response {
        device_id: "phone-1".to_string(),
        payload: deploy_approval(&meta, serial, &k),
    })
    .await;
    let result = deploy_result(&mut card).await;
    assert_eq!(result.outcome, DeployOutcome::Refused);
    assert_eq!(result.message, "Not installed: a root command is running.");
    assert!(stack.store.pending().is_some());
    assert_eq!(stack.store.peek_next_serial().unwrap(), serial);
}

/// Rule: the slot covers the instant between taking `Running` and the unit
/// starting: a deploy approved in that window is refused even though the
/// unit does not read active yet. And the card reader is not blocked while
/// the command runs: a `deploy_commit` sent then is processed at once.
///
/// Mutation: in `RootSlot::blocks_install`, consult only `active()`. Run:
/// the deploy installs. Second mutation: run the command inline in the card
/// reader. Run: the commit's answer never arrives.
#[tokio::test(flavor = "multi_thread")]
async fn while_a_root_command_runs_deploys_wait_and_the_reader_does_not() {
    let k = key();
    let (runner, started, release) = FakeRunner::holding();
    let stack = start(Options {
        runner,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let meta = stage_real_bundle(&stack.store);
    let mut card = Card::connect(&stack.card).await;
    let _asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    card.respond(approval(&pending, &k)).await;
    tokio::task::spawn_blocking(move || started.recv().unwrap())
        .await
        .unwrap();

    let serial = stack.store.peek_next_serial().unwrap();
    card.send(&TunToUpdater::Response {
        device_id: "phone-1".to_string(),
        payload: deploy_approval(&meta, serial, &k),
    })
    .await;
    let result = deploy_result(&mut card).await;
    assert_eq!(result.message, "Not installed: a root command is running.");
    assert!(stack.store.pending().is_some());

    // A hand-written awaiting deploy. Its commit must be answered while the
    // root command is still blocked in the runner.
    stack.store.clear_pending().unwrap();
    stack
        .store
        .write_watchdog_state(&awaiting_state("deploy-9", now_ms() + 600_000))
        .unwrap();
    card.send(&TunToUpdater::Commit {
        device_id: "phone-1".to_string(),
        request_id: "deploy-9".to_string(),
    })
    .await;
    // The poller may announce the hand-written awaiting state first.
    let mut committed = deploy_result(&mut card).await;
    if committed.outcome == DeployOutcome::AwaitingCommit {
        committed = deploy_result(&mut card).await;
    }
    assert_eq!(committed.outcome, DeployOutcome::Installed);
    assert_eq!(stack.runner.calls().len(), 1);
    release.send(()).unwrap();
    assert_eq!(card.root_result().await.outcome, RootOutcome::Ran);
}

// ---------------------------------------------------------------- replay

/// Rule: a new card connection is sent the deploy state first, then the
/// pending root card.
///
/// Mutation: drop the root replay in `card::handle_connection`. Run: the
/// second frame never arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_card_connection_replays_the_deploy_card_and_the_root_card() {
    let stack = start(Options::default()).await;
    let meta = stage_real_bundle(&stack.store);
    let mut first = Card::connect(&stack.card).await;
    let _asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = first.root_card().await;

    let mut second = Card::connect(&stack.card).await;
    match second.recv().await.expect("the deploy card") {
        UpdaterToTun::Card(card) => assert_eq!(card.request_id, meta.request_id),
        other => panic!("expected the deploy card first, got {other:?}"),
    }
    match second.recv().await.expect("the root card") {
        UpdaterToTun::RootCard(card) => assert_eq!(card, pending),
        other => panic!("expected the root card, got {other:?}"),
    }
}

/// Rule: an approved command says so while it runs. The first result for
/// it is `running`, sent before the command ends; a card connection opened
/// while it runs (a restarted tunneld) is offered that `running` result and
/// no card it could approve; the final result follows on both.
///
/// Mutation: drop the `running_result` replay in `card::handle_connection`.
/// Run: the second connection's first root frame is the final result, not
/// `running`, and the assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_command_is_published_and_replayed_until_it_ends() {
    let k = key();
    let (runner, started, release) = FakeRunner::holding();
    let stack = start(Options {
        runner,
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    card.respond(approval(&pending, &k)).await;

    let running = card.next_root_result().await;
    assert_eq!(running.request_id, pending.request_id);
    assert_eq!(running.outcome, RootOutcome::Running);
    assert_eq!(running.exit_code, None);
    assert_eq!(running.message, "");
    tokio::task::spawn_blocking(move || started.recv().unwrap())
        .await
        .unwrap();

    let mut second = Card::connect(&stack.card).await;
    match second.recv().await.expect("the running result") {
        UpdaterToTun::RootResult(r) => assert_eq!(r, running),
        other => panic!("expected the running result, got {other:?}"),
    }

    release.send(()).unwrap();
    let ran = card.next_root_result().await;
    assert_eq!(ran.outcome, RootOutcome::Ran);
    assert_eq!(ran.exit_code, Some(3));
    assert_eq!(second.root_result().await, ran);
    assert_eq!(asker.answer().await["outcome"], "ran");

    // Once it has ended there is nothing left to replay.
    assert!(stack.root.running_result().is_none());
}

/// Rule: with a deploy card and a root card pending together, each approval
/// verifies only against its own record: a root approval runs without
/// touching the deploy card or its serial, and the deploy then installs
/// under the serial it was shown.
///
/// Mutation: in `RootSlot::respond`, mint a serial (`store.next_serial()`)
/// on approval. Run: the serial assertion fails and the deploy is refused
/// for a serial mismatch.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_card_and_a_root_card_each_verify_against_their_own_record() {
    let k = key();
    let stack = start(Options {
        pin: Some(k.clone()),
        ..Options::default()
    })
    .await;
    let meta = stage_real_bundle(&stack.store);
    let serial = stack.store.peek_next_serial().unwrap();
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;

    // The deploy signature does not approve the root card.
    let deploy_signed = deploy_approval(&meta, serial, &k);
    card.respond(approval_with_sig(
        &pending.request_id,
        deploy_signed["deploy_sig"].as_str().unwrap(),
    ))
    .await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Refused);
    // The refusal ended that request; the resident asks again.
    assert_eq!(asker.answer().await["outcome"], "refused");
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;

    card.respond(approval(&pending, &k)).await;
    assert_eq!(asker.answer().await["outcome"], "ran");
    assert_eq!(stack.store.peek_next_serial().unwrap(), serial);
    assert_eq!(stack.store.pending().unwrap().request_id, meta.request_id);

    card.send(&TunToUpdater::Response {
        device_id: "phone-1".to_string(),
        payload: deploy_signed,
    })
    .await;
    let result = deploy_result(&mut card).await;
    assert_eq!(result.request_id, meta.request_id, "{result:?}");
    assert_eq!(result.serial, serial, "{result:?}");
    assert_eq!(result.outcome, DeployOutcome::AwaitingCommit, "{result:?}");
}

// ------------------- log growth, rate limit, connection permits, untrust race

/// Rule: a request that reaches the phone writes nothing to `log.jsonl`
/// (only decisions and outcomes are logged there), so a resident cannot
/// grow the log by asking and hanging up.
///
/// Mutation: append a log line in `RootSlot::register`. Run: the log is not
/// empty and the assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn asking_and_hanging_up_writes_nothing_to_the_log() {
    let stack = start(Options::default()).await;
    let mut card = Card::connect(&stack.card).await;
    for _ in 0..3 {
        let asker = Asker::ask(&stack.stage, &["id"], "/").await;
        card.root_card().await;
        drop(asker);
        assert_eq!(card.root_result().await.outcome, RootOutcome::Withdrawn);
    }
    assert!(stack.store.log_entries().unwrap().is_empty());
}

/// Rule: at most one request is put on the phone per
/// `ROOT_REGISTER_MIN_INTERVAL`; a faster one is answered `busy` even with
/// the slot empty.
///
/// The answer carries its own sentence, distinct from a card on the phone,
/// and the refusal is decided before the unit is probed, so a resident
/// asking in a loop spawns no `systemctl`.
///
/// Mutation: drop the interval check in `RootSlot::register`. Run: the
/// second request gets a card and the `busy` assertion fails. Second
/// mutation: probe the unit before the interval check. Run: the probe count
/// moves and the last assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn registrations_are_rate_limited() {
    let stack = start(Options {
        register_interval: Duration::from_secs(60),
        ..Options::default()
    })
    .await;
    let mut card = Card::connect(&stack.card).await;
    let _first = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    card.respond(decline(&pending.request_id)).await;
    assert_eq!(card.root_result().await.outcome, RootOutcome::Declined);
    assert!(stack.root.pending_card().is_none());
    let probes = stack.runner.active_calls.load(Ordering::SeqCst);
    let mut second = Asker::ask(&stack.stage, &["id"], "/").await;
    let answer = second.answer().await;
    assert_eq!(answer["outcome"], "busy");
    assert_eq!(
        answer["error"],
        "Too many root requests. Wait a moment and try again."
    );
    assert_eq!(stack.runner.active_calls.load(Ordering::SeqCst), probes);
}

/// Rule: a refused `root` request keeps its connection permit until its
/// connection is over, so held-open refused requests can never occupy more
/// than `MAX_CONCURRENT_CONNECTIONS` blocking workers: a further connection
/// waits, and is served once they close.
///
/// Mutation: release the permit before answering a refused request. Run:
/// the third connection is answered while the two are still open, and the
/// quiet-window assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn refused_root_requests_keep_their_permit_until_they_close() {
    let stack = start(Options {
        stage: StageConfig {
            max_concurrent_connections: 2,
            ..StageConfig::default()
        },
        ..Options::default()
    })
    .await;
    let mut a = Asker::send_line(&stack.stage, r#"{"verb":"root"}"#).await;
    let mut b = Asker::send_line(&stack.stage, r#"{"verb":"root"}"#).await;
    assert_eq!(a.answer().await["outcome"], "refused");
    assert_eq!(b.answer().await["outcome"], "refused");

    // Both still hold their write half open. A third connection must wait.
    let mut third = Asker::send_line(&stack.stage, r#"{"verb":"cancel"}"#).await;
    let mut line = String::new();
    let early = tokio::time::timeout(
        Duration::from_millis(300),
        third.reader.read_line(&mut line),
    )
    .await;
    assert!(
        early.is_err(),
        "answered while both permits were held: {line:?}"
    );

    drop(a);
    drop(b);
    let answer = third.answer().await;
    assert_eq!(answer["ok"], true, "{answer}");
}

/// Rule: an untrust that completes between an approval's first
/// verification and its transition to running refuses the approval: the
/// signature is checked again, against the pinned keys as they are then,
/// inside the transition.
///
/// The approval is held at the gate (a brief hold, which it waits out)
/// after its first verification; the key is removed; the gate is released.
///
/// Mutation: drop the second verification in the transition. Run: the
/// command runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_untrust_before_the_transition_refuses_the_approval() {
    let k = key();
    let stack = start(Options {
        gate_retry: Duration::from_millis(1500),
        ..Options::default()
    })
    .await;
    let fingerprint = pin_signer(&stack.store, &k);
    let mut card = Card::connect(&stack.card).await;
    let mut asker = Asker::ask(&stack.stage, &["id"], "/").await;
    let pending = card.root_card().await;
    let (done, holder) = hold_gate(&stack.gate).await;
    card.respond(approval(&pending, &k)).await;
    window_async(
        Duration::from_millis(100),
        "the approval passes its first verification and waits at the gate",
    )
    .await;
    stack.store.untrust_signer(&fingerprint).unwrap();
    done.send(()).unwrap();
    holder.join().unwrap();
    let refused = card.root_result().await;
    assert_eq!(refused.outcome, RootOutcome::Refused);
    assert_eq!(
        refused.message,
        "Not run: this device's deploy key is not trusted."
    );
    assert!(stack.runner.calls().is_empty());
    drop(asker.writer.take());
}

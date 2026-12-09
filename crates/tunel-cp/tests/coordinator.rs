#[path = "support/rebind.rs"]
mod rebind;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use proto::testing::{wait, window, WAIT};

use tunel_cp::adapter::{CpToShim, McpRequest, McpResponse, ShimToCp};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{self, CpBuilder};

struct TestLauncher;

impl ResidentLauncher for TestLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

fn record(
    model_id: &str,
    name: &str,
    harness: proto::harness::Harness,
    coordinator: bool,
    workspace: &Path,
) -> ResidentRecord {
    ResidentRecord {
        model_id: model_id.into(),
        unit: format!("unit-{model_id}"),
        dir: workspace.into(),
        mandate_path: workspace.join("agents/mandate.md"),
        session_id: Some(format!("session-{model_id}")),
        state: ResidentState::Running,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 1,
        state_since: 1,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: name.into(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator,
            can_spawn: false,
        },
        execution: Default::default(),
    }
}

fn seed_projected_message(
    store_dir: &Path,
    limits: tunel_cp::message_journal::MessageJournalLimits,
    exchange_id: &str,
) {
    use tunel_cp::message_journal::{
        MessageDirection, MessageDraft, MessageOutcome, PROJECTION_RECEIPT_VERSION,
    };
    let mut journal = testing::open_message_journal_with_limits(store_dir, limits).unwrap();
    let created_at_ms = proto::frame::now_ms();
    let message = journal
        .append_pending(MessageDraft {
            exchange_id: exchange_id.into(),
            sender_id: "planner".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms,
            text: "pre-existing bounded journal record".into(),
            native_context: None,
        })
        .unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::Refused,
            created_at_ms + 1,
        )
        .unwrap();
    for participant in ["planner", "worker"] {
        for stage in [MessageOutcome::Pending, MessageOutcome::Refused] {
            journal
                .record_projection_receipt(
                    &message.message_id,
                    participant,
                    stage,
                    PROJECTION_RECEIPT_VERSION,
                )
                .unwrap();
        }
    }
}

fn seed_transport_accepted_message(
    store_dir: &Path,
    exchange_id: &str,
) -> (tunel_cp::message_journal::MessageRecord, usize) {
    use tunel_cp::message_journal::{
        MessageDirection, MessageDraft, MessageJournalLimits, MessageOutcome,
    };
    let mut journal =
        testing::open_message_journal_with_limits(store_dir, MessageJournalLimits::default())
            .unwrap();
    let created_at_ms = proto::frame::now_ms();
    let record = journal
        .append_pending(MessageDraft {
            exchange_id: exchange_id.into(),
            sender_id: "planner".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms,
            text: "previously dispatched coordinator message".into(),
            native_context: None,
        })
        .unwrap();
    journal.mark_dispatch_started(&record.message_id).unwrap();
    journal
        .transition_outcome(
            &record.message_id,
            MessageOutcome::TransportAccepted,
            created_at_ms,
        )
        .unwrap();
    let accepted_reservation_bytes = journal.reserved_capacity_bytes_for_test();
    (record, accepted_reservation_bytes)
}

fn read_line(stream: &mut std::os::unix::net::UnixStream) -> anyhow::Result<String> {
    stream.set_read_timeout(Some(WAIT))?;
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    Ok(line)
}

fn coordinator_relay_socket(dir: &Path, basename: &str) -> std::path::PathBuf {
    let path = dir.join(basename);
    assert!(
        path.starts_with(dir),
        "relay socket escaped the authorized temp root: {path:?}"
    );
    assert!(
        path.as_os_str().as_bytes().len() < 108,
        "relay socket exceeds AF_UNIX sun_path with its terminating NUL: {} bytes at {path:?}",
        path.as_os_str().as_bytes().len()
    );
    path
}

struct StdioMcpClient {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    finished: bool,
}

impl StdioMcpClient {
    fn spawn(relay_socket: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
            .arg("--mcp-bridge")
            .env(tunel_cp::mcp::RELAY_SOCKET_ENV, relay_socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            finished: false,
        };
        let initialized = client.request(serde_json::json!({
            "jsonrpc":"2.0",
            "id":"initialize",
            "method":"initialize",
            "params":{"protocolVersion":"2025-11-25"}
        }));
        assert_eq!(initialized["id"], "initialize");
        client.notify(serde_json::json!({
            "jsonrpc":"2.0",
            "method":"notifications/initialized"
        }));
        client
    }

    fn request(&mut self, request: serde_json::Value) -> serde_json::Value {
        let input = self.input.as_mut().expect("bridge stdin is open");
        writeln!(input, "{request}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn notify(&mut self, notification: serde_json::Value) {
        writeln!(self.input.as_mut().unwrap(), "{notification}").unwrap();
    }

    fn list_tools(&mut self, request_id: &str) -> serde_json::Value {
        self.request(serde_json::json!({
            "jsonrpc":"2.0", "id":request_id, "method":"tools/list", "params":{}
        }))
    }

    fn call_tool(
        &mut self,
        request_id: &str,
        name: &str,
        arguments: serde_json::Value,
    ) -> serde_json::Value {
        self.request(serde_json::json!({
            "jsonrpc":"2.0",
            "id":request_id,
            "method":"tools/call",
            "params":{"name":name, "arguments":arguments}
        }))
    }

    fn finish(mut self) {
        drop(self.input.take());
        assert!(self.child.wait().unwrap().success());
        self.finished = true;
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn serve_cp_mcp_bridge(
    relay_socket: &Path,
    model_id: String,
    cp: Arc<tunel_cp::daemon::Cp>,
    shim: UnixStream,
    requests: usize,
) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(relay_socket).unwrap();
    thread::spawn(move || {
        let mut shim_reader = BufReader::new(shim);
        for _ in 0..requests {
            let (mut relay_stream, _) = listener.accept().unwrap();
            // Reset the shared socket timeout for this wait. A clone can retain the 100 ms
            // timeout from a negative assertion and prematurely fail while the daemon prepares
            // its answer.
            shim_reader.get_ref().set_read_timeout(Some(WAIT)).unwrap();
            let mut relay_reader = BufReader::new(relay_stream.try_clone().unwrap());
            let mut relay_line = String::new();
            relay_reader.read_line(&mut relay_line).unwrap();
            let request: tunel_cp::mcp::RelayRequest = serde_json::from_str(&relay_line).unwrap();
            testing::deliver_registered_shim_message(
                &cp,
                ShimToCp::McpRequest {
                    model_id: model_id.clone(),
                    request_id: request.request_id.clone(),
                    request: request.request,
                },
            )
            .unwrap();
            loop {
                let mut cp_line = String::new();
                shim_reader.read_line(&mut cp_line).unwrap();
                let response: CpToShim = serde_json::from_str(&cp_line).unwrap();
                let CpToShim::McpResponse {
                    request_id,
                    response,
                } = response
                else {
                    panic!("unexpected shim frame while waiting for MCP response: {response:?}");
                };
                if request_id != request.request_id {
                    continue;
                }
                serde_json::to_writer(
                    &mut relay_stream,
                    &tunel_cp::mcp::RelayReply {
                        request_id,
                        response,
                    },
                )
                .unwrap();
                relay_stream.write_all(b"\n").unwrap();
                break;
            }
        }
    })
}

fn response_text(response: &serde_json::Value) -> &str {
    response["result"]["content"][0]["text"]
        .as_str()
        .expect("successful MCP tool result has text content")
}

#[track_caller]
fn assert_no_shim_message(stream: &UnixStream) {
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut line = String::new();
    let error = BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut line)
        .expect_err("no message may be dispatched");
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
}

#[test]
fn coordinator_routes_to_an_independent_codex_resident_and_persists_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "coordinator",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut coordinator = testing::connect_shim(&cp, "coordinator");
    let mut worker = testing::connect_shim(&cp, "worker");

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "coordinator".into(),
            request_id: "send-1".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Check the failing parser test.".into(),
            },
        },
    )
    .unwrap();

    let line = read_line(&mut worker).expect("the independent target receives a message");
    let dispatched: CpToShim = serde_json::from_str(&line).unwrap();
    let CpToShim::ResidentMessage {
        message_id,
        request_id: _,
        text,
    } = dispatched
    else {
        panic!("unexpected target command: {dispatched:?}");
    };

    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(journal_path).expect("journal precedes dispatch"))
            .unwrap();
    let entry = journal["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .expect("dispatch identity is already journaled");
    assert!(
        entry["outcome"] == "pending" || entry["outcome"] == "transport-accepted",
        "a transport write cannot claim harness acceptance: {}",
        entry["outcome"]
    );
    assert_eq!(entry["outcome_history"][0]["outcome"], "pending");
    for participant in ["coordinator", "worker"] {
        assert!(
            entry["projection_receipts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|receipt| {
                    receipt["participant_id"] == participant && receipt["outcome"] == "pending"
                }),
            "pending projection receipt missing for {participant}"
        );
    }
    assert_eq!(entry["sender_id"], "coordinator");
    assert_eq!(entry["recipient_id"], "worker");
    assert!(text.contains("Planner"));
    assert!(text.contains(&entry["exchange_id"].as_str().unwrap().to_owned()));
    assert!(text.contains("Check the failing parser test."));

    // The socket write alone must not answer the coordinator before the harness reports its
    // outcome.
    assert_no_shim_message(&coordinator);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut coordinator).unwrap()).unwrap();
    assert_eq!(response["response"]["status"], "coordinator_message");
    assert_eq!(response["response"]["outcome"], "harness-accepted");
}

#[test]
fn ordinary_resident_cannot_initiate_an_exchange_or_deliver_to_a_peer() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "ordinary",
            "Ordinary",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Private worker",
            proto::harness::Harness::ClaudeCode,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut ordinary = testing::connect_shim(&cp, "ordinary");
    let worker = testing::connect_shim(&cp, "worker");

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "ordinary".into(),
            request_id: "ordinary-send".into(),
            request: McpRequest::SendMessage {
                to: "worker".into(),
                text: "This must not leave the caller.".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut ordinary).unwrap()).unwrap();
    assert_eq!(response["response"]["status"], "coordinator_message");
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());

    assert_no_shim_message(&worker);
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    assert!(!tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir).exists());
}

#[test]
fn full_exchange_registry_refuses_new_route_before_journal_projection_or_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let message_limits = tunel_cp::message_journal::MessageJournalLimits {
        max_bytes: 64 * 1024,
        max_records: 8,
        max_tombstones: 8,
    };
    let exchange_limits = tunel_cp::exchange::ExchangeRegistryLimits {
        max_bytes: 4096,
        max_bindings: 1,
        max_tombstones: 8,
    };
    let mut exchanges =
        testing::open_exchange_registry_with_limits(&cfg.store_dir, exchange_limits).unwrap();
    exchanges
        .begin_coordinator_exchange(
            &testing::coordinator_principal_for_test("planner", true).unwrap(),
            "already-bound",
            testing::independent_reply_principal_for_test("already-bound").unwrap(),
        )
        .unwrap();
    let exchange_path = tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir);
    let exchange_before = std::fs::read(&exchange_path).unwrap();
    drop(exchanges);

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .coordinator_store_limits_for_test(message_limits, exchange_limits)
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-exchange-capacity".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "must be refused by the full exchange store".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert_eq!(std::fs::read(&exchange_path).unwrap(), exchange_before);
    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    assert!(
        !journal_path.exists(),
        "capacity refusal must not append a message"
    );
    let trace =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap();
    assert!(trace
        .range("trace/planner", 0, u64::MAX)
        .unwrap()
        .is_empty());
    assert!(trace.range("trace/worker", 0, u64::MAX).unwrap().is_empty());
    assert_no_shim_message(&worker);
    assert!(std::fs::metadata(exchange_path).unwrap().len() <= exchange_limits.max_bytes as u64);
}

#[test]
fn full_message_journal_refuses_new_route_before_exchange_commit_or_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let message_limits = tunel_cp::message_journal::MessageJournalLimits {
        max_bytes: 64 * 1024,
        max_records: 1,
        max_tombstones: 8,
    };
    let exchange_limits = tunel_cp::exchange::ExchangeRegistryLimits {
        max_bytes: 4096,
        max_bindings: 8,
        max_tombstones: 8,
    };
    seed_projected_message(&cfg.store_dir, message_limits, "already-journaled");
    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let journal_before = std::fs::read(&journal_path).unwrap();

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .coordinator_store_limits_for_test(message_limits, exchange_limits)
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    let before_projection_count =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap()
            .range("trace/planner", 0, u64::MAX)
            .unwrap()
            .len();
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-journal-capacity".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "must be refused by the full journal".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert_eq!(std::fs::read(&journal_path).unwrap(), journal_before);
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    let after_projection_count =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap()
            .range("trace/planner", 0, u64::MAX)
            .unwrap()
            .len();
    assert_eq!(after_projection_count, before_projection_count);
    assert_no_shim_message(&worker);
    assert!(std::fs::metadata(journal_path).unwrap().len() <= message_limits.max_bytes as u64);
}

#[test]
fn full_message_journal_refuses_reply_on_existing_binding_without_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let message_limits = tunel_cp::message_journal::MessageJournalLimits {
        max_bytes: 64 * 1024,
        max_records: 1,
        max_tombstones: 8,
    };
    let exchange_limits = tunel_cp::exchange::ExchangeRegistryLimits {
        max_bytes: 4096,
        max_bindings: 8,
        max_tombstones: 8,
    };
    let mut exchanges =
        testing::open_exchange_registry_with_limits(&cfg.store_dir, exchange_limits).unwrap();
    let binding = exchanges
        .begin_coordinator_exchange(
            &testing::coordinator_principal_for_test("planner", true).unwrap(),
            "worker",
            testing::independent_reply_principal_for_test("worker").unwrap(),
        )
        .unwrap();
    let exchange_path = tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir);
    let exchange_before = std::fs::read(&exchange_path).unwrap();
    drop(exchanges);
    seed_projected_message(&cfg.store_dir, message_limits, &binding.exchange_id);
    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let journal_before = std::fs::read(&journal_path).unwrap();

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .coordinator_store_limits_for_test(message_limits, exchange_limits)
        .bind();
    let planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "worker".into(),
            request_id: "reply-journal-capacity".into(),
            request: McpRequest::ReplyMessage {
                exchange_id: binding.exchange_id,
                text: "reply must be refused by the full journal".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert_eq!(std::fs::read(&journal_path).unwrap(), journal_before);
    assert_eq!(std::fs::read(&exchange_path).unwrap(), exchange_before);
    assert_no_shim_message(&planner);
    assert!(std::fs::metadata(journal_path).unwrap().len() <= message_limits.max_bytes as u64);
    assert!(std::fs::metadata(exchange_path).unwrap().len() <= exchange_limits.max_bytes as u64);
}

#[test]
fn forget_holds_lifecycle_claim_before_admission_until_refusal_or_tombstone_completion() {
    use sha2::{Digest, Sha256};
    use std::sync::{mpsc, Barrier};
    use tunel_cp::daemon::{Cp, StopMode};

    for has_child in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
        let cfg = builder.config();
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let mut retiring = record(
            "retiring",
            "Retiring",
            proto::harness::Harness::ClaudeCode,
            false,
            dir.path(),
        );
        retiring.state = ResidentState::Stopped;
        retiring.session_id = None;
        registry.insert(retiring.clone()).unwrap();
        if has_child {
            retiring.model_id = "child".into();
            retiring.parent_id = Some("retiring".into());
            registry.insert(retiring).unwrap();
        }
        drop(registry);
        let cp = builder.bind();
        let capacity_pause =
            (!has_child).then(|| testing::pause_after_retirement_capacity_preflight(&cp));
        let (selected_tx, selected_rx) = mpsc::channel();
        let release = Arc::new(Barrier::new(2));
        let hook_release = release.clone();
        testing::pause_before_retirement_admission_for_test(
            &cp,
            Arc::new(move |id| {
                assert_eq!(id, "retiring");
                selected_tx.send(()).unwrap();
                hook_release.wait();
            }),
        );
        let forgetting_cp = cp.clone();
        let forgetting =
            thread::spawn(move || testing::forget_resident(&forgetting_cp, "retiring"));
        wait(
            "forget after evidence, before admission",
            || match selected_rx.try_recv() {
                Ok(()) => Ok(Some(())),
                Err(mpsc::TryRecvError::Empty) => Ok(None),
                Err(error) => Err(error.to_string()),
            },
        );

        let one_shot = Arc::new(Cp::open(cfg.clone(), Arc::new(TestLauncher)).unwrap());
        let (contended_tx, contended_rx) = mpsc::channel();
        testing::on_lifecycle_flock_contention(
            &one_shot,
            Arc::new(move |id| {
                assert_eq!(id, "retiring");
                contended_tx.send(()).unwrap();
            }),
        );
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let release_stop = Arc::new(Barrier::new(2));
        let hook_release_stop = release_stop.clone();
        let acquired_cfg = cfg.clone();
        testing::set_grant_gate_hook(
            &one_shot,
            Arc::new(move |point| {
                if point != "hard-stop-gate-acquired" {
                    return;
                }
                // Read durable retirement state at Stop acquisition, before Stop changes it or
                // the test joins forget.
                let path = tunel_cp::retirement::RetirementStore::path_under_store(
                    &acquired_cfg.store_dir,
                );
                let phase = match std::fs::read(path) {
                    Ok(bytes) => Some(
                        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["retirements"]
                            [0]["phase"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => panic!("read retirement at Stop acquisition: {error}"),
                };
                let registry = Registry::load_or_create(&acquired_cfg.registry_path).unwrap();
                acquired_tx
                    .send((
                        phase,
                        registry.get("retiring").is_some(),
                        registry.get("child").is_some(),
                    ))
                    .unwrap();
                drop(registry);
                hook_release_stop.wait();
            }),
        );
        let (done_tx, done_rx) = mpsc::channel();
        let stopping = thread::spawn(move || {
            done_tx
                .send(one_shot.stop_resident("retiring", StopMode::Stop))
                .unwrap();
        });
        wait(
            "competing stop to contend on the actual lifecycle flock",
            || match contended_rx.try_recv() {
                Ok(()) => Ok(Some(())),
                Err(mpsc::TryRecvError::Empty) => match done_rx.try_recv() {
                    Ok(result) => Err(format!("stop escaped forget's claim: {result:?}")),
                    Err(mpsc::TryRecvError::Empty) => Ok(None),
                    Err(error) => Err(error.to_string()),
                },
                Err(error) => Err(error.to_string()),
            },
        );
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(!tunel_cp::retirement::RetirementStore::path_under_store(&cfg.store_dir).exists());
        release.wait();
        if let Some((at_capacity, finish_capacity)) = capacity_pause {
            at_capacity.wait();
            // Check the kernel lock directly to detect an early release even if the competing
            // Stop thread is descheduled.
            let path = cfg.store_dir.join("control").join(format!(
                "lifecycle-{}.lock",
                hex::encode(Sha256::digest(b"retiring"))
            ));
            let error = proto::lockfile::exclusive(&path, false)
                .expect_err("forget must retain its lifecycle claim through capacity preflight");
            assert_eq!(
                error.to_string(),
                format!(
                    "could not lock {}: {}",
                    path.display(),
                    std::io::Error::from_raw_os_error(libc::EWOULDBLOCK)
                )
            );
            finish_capacity.wait();
        }
        let (phase_at_acquisition, retiring_at_acquisition, child_at_acquisition) = wait(
            "competing Stop acquisition at the refusal or tombstone boundary",
            || match acquired_rx.try_recv() {
                Ok(snapshot) => Ok(Some(snapshot)),
                Err(mpsc::TryRecvError::Empty) => Ok(None),
                Err(error) => Err(error.to_string()),
            },
        );
        assert_eq!(
            phase_at_acquisition.as_deref(),
            if has_child { None } else { Some("Forgotten") },
            "Stop acquired the lifecycle claim before forget's durable decision"
        );
        assert_eq!(retiring_at_acquisition, has_child);
        assert_eq!(child_at_acquisition, has_child);
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(
            forgetting.join().unwrap().unwrap(),
            if has_child {
                "has-children"
            } else {
                "forgotten"
            }
        );
        release_stop.wait();
        let stopped = wait(
            "competing stop after forget releases its claims",
            || match done_rx.try_recv() {
                Ok(result) => Ok(Some(result)),
                Err(mpsc::TryRecvError::Empty) => Ok(None),
                Err(error) => Err(error.to_string()),
            },
        )
        .unwrap();
        stopping.join().unwrap();
        // The launcher returns `NotFound` even after refusal leaves the stopped row. Inspect the
        // registry to distinguish refusal from completed retirement.
        assert_eq!(stopped, "not-found");
        assert_eq!(
            testing::resident_record(&cp, "retiring").unwrap().is_some(),
            has_child
        );
        let path = tunel_cp::retirement::RetirementStore::path_under_store(&cfg.store_dir);
        if has_child {
            assert!(!path.exists(), "refusal must precede the tombstone");
        } else {
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(saved["retirements"][0]["phase"], "Forgotten");
        }
        testing::shutdown(&cp);
    }
}

#[test]
fn retirement_capacity_preflight_serializes_harness_and_deadline_outcomes() {
    use tunel_cp::exchange::ExchangeRegistryLimits;
    use tunel_cp::message_journal::MessageJournalLimits;

    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
    let cfg = builder.config();
    let exchange_limits = ExchangeRegistryLimits {
        max_bytes: 4096,
        max_bindings: 4,
        max_tombstones: 4,
    };
    let mut exchanges =
        testing::open_exchange_registry_with_limits(&cfg.store_dir, exchange_limits).unwrap();
    let binding = exchanges
        .begin_coordinator_exchange(
            &testing::coordinator_principal_for_test("planner", true).unwrap(),
            "worker",
            testing::independent_reply_principal_for_test("worker").unwrap(),
        )
        .unwrap();
    drop(exchanges);

    let (seeded, accepted_reservation_bytes) =
        seed_transport_accepted_message(&cfg.store_dir, &binding.exchange_id);
    let message_limits = MessageJournalLimits {
        max_bytes: accepted_reservation_bytes,
        max_records: 4,
        max_tombstones: 4,
    };
    let journal =
        testing::open_message_journal_with_limits(&cfg.store_dir, message_limits).unwrap();
    // Exercise equal timestamps because seeded events can share one clock tick.
    journal
        .ensure_retirement_capacity("planner", seeded.created_at_ms)
        .expect("retirement fits beside the reserved HarnessAccepted outcome");
    drop(journal);

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let mut planner = record(
        "planner",
        "Planner",
        proto::harness::Harness::Codex,
        true,
        dir.path(),
    );
    planner.state = ResidentState::Stopped;
    registry.insert(planner).unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let cp = builder
        .coordinator_store_limits_for_test(message_limits, exchange_limits)
        .bind();
    let worker = testing::connect_shim(&cp, "worker");
    let (selected, release) = testing::pause_after_retirement_capacity_preflight(&cp);
    let forgetting_cp = Arc::clone(&cp);
    let forgetting = thread::spawn(move || testing::forget_resident(&forgetting_cp, "planner"));
    selected.wait();

    let (outcome_started_tx, outcome_started_rx) = std::sync::mpsc::channel();
    let (outcome_done_tx, outcome_done_rx) = std::sync::mpsc::channel();
    let outcome_cp = Arc::clone(&cp);
    let outcome_message_id = seeded.message_id.clone();
    let outcome_thread = thread::spawn(move || {
        outcome_started_tx.send(()).unwrap();
        let result = testing::deliver_registered_shim_message(
            &outcome_cp,
            ShimToCp::ResidentMessageOutcome {
                model_id: "worker".into(),
                message_id: outcome_message_id.clone(),
                request_id: outcome_message_id,
                outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
            },
        );
        outcome_done_tx.send(result).unwrap();
    });

    let (reconcile_started_tx, reconcile_started_rx) = std::sync::mpsc::channel();
    let (reconcile_done_tx, reconcile_done_rx) = std::sync::mpsc::channel();
    let reconcile_cp = Arc::clone(&cp);
    let reconcile_at_ms = seeded.created_at_ms
        + tunel_cp::message_journal::MESSAGE_OUTCOME_DEADLINE.as_millis() as u64;
    let reconcile_thread = thread::spawn(move || {
        reconcile_started_tx.send(()).unwrap();
        let result = testing::reconcile_coordinator_messages_at(&reconcile_cp, reconcile_at_ms);
        reconcile_done_tx.send(result).unwrap();
    });
    outcome_started_rx.recv_timeout(WAIT).unwrap();
    reconcile_started_rx.recv_timeout(WAIT).unwrap();

    // Both workers have entered their calls while retirement is paused after capacity
    // preflight. Neither may change the journal whose capacity was checked.
    let outcome_completed_during_preflight = outcome_done_rx
        .recv_timeout(Duration::from_millis(100))
        .ok();
    let reconciliation_completed_during_preflight = reconcile_done_rx
        .recv_timeout(Duration::from_millis(100))
        .ok();
    let outcome_was_blocked = outcome_completed_during_preflight.is_none();
    let reconciliation_was_blocked = reconciliation_completed_during_preflight.is_none();
    release.wait();

    let forgotten = forgetting.join().unwrap();
    let outcome_result = outcome_completed_during_preflight
        .unwrap_or_else(|| outcome_done_rx.recv_timeout(WAIT).unwrap());
    let reconciliation_result = reconciliation_completed_during_preflight
        .unwrap_or_else(|| reconcile_done_rx.recv_timeout(WAIT).unwrap());
    outcome_thread.join().unwrap();
    reconcile_thread.join().unwrap();

    assert!(
        outcome_was_blocked,
        "recipient outcome must wait behind retirement admission"
    );
    assert!(
        reconciliation_was_blocked,
        "deadline reconciliation must wait behind retirement admission"
    );
    assert_eq!(forgotten.unwrap(), "forgotten");
    outcome_result.unwrap();
    reconciliation_result.unwrap();

    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::message_journal::MessageJournal::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    let message = journal["messages"][0].as_object().unwrap();
    assert_eq!(message["message_id"], seeded.message_id);
    assert_eq!(message["outcome"], "unknown");
    assert!(!message["outcome_history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|stage| stage["outcome"] == "harness-accepted"));
    let retirement: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(retirement["retirements"][0]["phase"], "Forgotten");
    assert!(testing::resident_record(&cp, "planner").unwrap().is_none());
    assert_no_shim_message(&worker);
}

#[test]
fn measured_claude_coordinator_keeps_spawn_behind_zero_card_gate() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("claude-version");
    std::fs::write(
        &bin,
        "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\nprintf '2.1.296 (Claude Code)\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .claude_bin(bin.to_string_lossy())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "tools".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(!tools.iter().any(|tool| tool["name"] == "launch_resident"));
    for name in ["list_residents", "send_message"] {
        assert!(
            tools.iter().any(|tool| tool["name"] == name),
            "missing {name}"
        );
    }
    testing::set_mcp_launch_resident_enabled_for_test(&cp, true);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "tools-test-override".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert!(response["response"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "launch_resident"));
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "authority-still-required".into(),
            request: McpRequest::LaunchResident {
                name: "Blocked".into(),
                harness: proto::harness::Harness::ClaudeCode,
                dir: dir.path().join("child").to_string_lossy().into_owned(),
                prompt: "not delivered".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let McpResponse::Unsupported { detail } =
        serde_json::from_value(response["response"].clone()).unwrap()
    else {
        panic!("authority must still be checked")
    };
    assert!(
        !detail.contains("launch delegation is disabled"),
        "{detail}"
    );
    assert!(testing::pending_approval_counts(&cp).is_empty());
}

#[test]
fn coordinator_directory_and_tool_list_are_narrow_and_authenticated() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    for (id, name, coordinator) in [
        ("planner", "Planner", true),
        ("worker", "Implementer", false),
        ("ordinary", "Observer", false),
    ] {
        registry
            .insert(record(
                id,
                name,
                proto::harness::Harness::Codex,
                coordinator,
                dir.path(),
            ))
            .unwrap();
    }
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut ordinary = testing::connect_shim(&cp, "ordinary");

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "ordinary".into(),
            request_id: "tools-ordinary".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut ordinary).unwrap()).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(!tools.iter().any(|tool| tool["name"] == "list_residents"));
    assert!(!tools.iter().any(|tool| tool["name"] == "send_message"));
    assert!(!tools.iter().any(|tool| tool["name"] == "launch_resident"));
    assert!(tools.iter().any(|tool| tool["name"] == "request_access"));
    assert!(tools.iter().any(|tool| tool["name"] == "operation_status"));

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "ordinary".into(),
            request_id: "launch-disabled".into(),
            request: McpRequest::LaunchResident {
                name: "Not launched".into(),
                harness: proto::harness::Harness::Codex,
                dir: dir.path().join("child").to_string_lossy().into_owned(),
                prompt: "must not be delivered".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut ordinary).unwrap()).unwrap();
    assert!(matches!(
        serde_json::from_value::<McpResponse>(response["response"].clone()).unwrap(),
        McpResponse::Unsupported { .. }
    ));
    let (spawn_state_path, _) = tunel_cp::spawn::SpawnStore::paths_below(&cfg.store_dir);
    assert!(
        !spawn_state_path.exists(),
        "a refused call creates no spawn operation"
    );
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(
        registry.list().len(),
        3,
        "a refused call creates no child row"
    );
    drop(registry);

    // Override only the compatibility gate in this test. This is neither a production default
    // nor evidence of live harness compatibility.
    testing::set_mcp_launch_resident_enabled_for_test(&cp, true);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "ordinary".into(),
            request_id: "tools-future-compatible".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut ordinary).unwrap()).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "launch_resident"));

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "ordinary".into(),
            request_id: "launch-enabled-check".into(),
            request: McpRequest::LaunchResident {
                name: "Not launched because authority is unknown".into(),
                harness: proto::harness::Harness::Codex,
                dir: dir.path().join("child").to_string_lossy().into_owned(),
                prompt: "still subject to authority checks".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut ordinary).unwrap()).unwrap();
    let McpResponse::Unsupported { detail } =
        serde_json::from_value::<McpResponse>(response["response"].clone()).unwrap()
    else {
        panic!("the parent without current authority must still be refused")
    };
    assert!(
        !detail.contains("launch delegation is disabled"),
        "{detail}"
    );

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "tools-planner".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "send_message"));

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "residents".into(),
            request: McpRequest::ListResidents,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let resident = response["response"]["residents"][0].as_object().unwrap();
    assert_eq!(resident.len(), 5);
    assert!(resident.contains_key("name"));
    assert!(resident.contains_key("harness"));
    assert!(resident.contains_key("workspace_label"));
    assert!(resident.contains_key("lifecycle"));
    assert!(resident.contains_key("spawned"));
    assert!(!resident.contains_key("model_id"));
    assert!(!resident.contains_key("session_id"));
    assert!(!resident.contains_key("dir"));
}

/// Inserts a coordinator `planner` and `count` ordinary residents named by
/// `name_of`, and returns every id in id order. The ids are inserted out of
/// order, so a list in id order cannot come from insertion order by accident.
/// `large` gives every resident a workspace label of characters JSON escapes,
/// which the tool result then escapes again as text, so a few dozen residents
/// are beyond the byte bound.
fn seed_directory(
    dir: &Path,
    count: usize,
    name_of: impl Fn(usize) -> String,
    large: bool,
) -> Vec<String> {
    let cfg = CpBuilder::new(dir).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir,
        ))
        .unwrap();
    for step in 0..count {
        let index = (step * 37) % count;
        let id = format!("resident-{index:04}");
        let workspace = if large {
            dir.join(format!("{id}{}", "\\".repeat(200)))
        } else {
            dir.to_path_buf()
        };
        registry
            .insert(record(
                &id,
                &name_of(index),
                proto::harness::Harness::Codex,
                false,
                &workspace,
            ))
            .unwrap();
    }
    let mut ids: Vec<String> = registry
        .list()
        .into_iter()
        .map(|record| record.model_id.clone())
        .collect();
    ids.sort();
    ids
}

/// A name at its size limit, made of characters JSON escapes.
fn large_name(index: usize) -> String {
    format!(
        "{index:04}{}",
        "\"".repeat(proto::action::MAX_RESIDENT_NAME_CHARS - 4)
    )
}

fn names_in_id_order(ids: &[String], name_of: impl Fn(usize) -> String) -> Vec<String> {
    ids.iter()
        .map(|id| match id.strip_prefix("resident-") {
            Some(index) => name_of(index.parse().unwrap()),
            None => "Planner".into(),
        })
        .collect()
}

/// The `response` of the control plane's answer, as the JSON on the shim's
/// socket.
fn list_raw(
    cp: &Arc<tunel_cp::daemon::Cp>,
    planner: &mut UnixStream,
    request_id: &str,
    after: Option<&str>,
) -> serde_json::Value {
    testing::deliver_registered_shim_message(
        cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: request_id.into(),
            request: match after {
                None => McpRequest::ListResidents,
                Some(after) => McpRequest::ListResidentsAfter {
                    after: after.into(),
                },
            },
        },
    )
    .unwrap();
    let line: serde_json::Value = serde_json::from_str(&read_line(planner).unwrap()).unwrap();
    assert_eq!(line["op"], "mcp_response", "{line}");
    assert_eq!(line["request_id"], request_id);
    line["response"].clone()
}

fn list_page(
    cp: &Arc<tunel_cp::daemon::Cp>,
    planner: &mut UnixStream,
    request_id: &str,
    after: Option<&str>,
) -> McpResponse {
    serde_json::from_value(list_raw(cp, planner, request_id, after)).unwrap()
}

fn residents_page(response: McpResponse) -> (Vec<String>, Option<String>) {
    let McpResponse::Residents { residents, next } = response else {
        panic!("expected residents, got {response:?}");
    };
    (
        residents
            .into_iter()
            .map(|resident| resident.name)
            .collect(),
        next,
    )
}

/// `McpResponse::Residents` as a shim built before pages existed declares it.
/// That shim still runs after a deploy, until its resident is relaunched.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum PrePagingResponse {
    Residents {
        residents: Vec<tunel_cp::adapter::ResidentSummary>,
    },
}

#[test]
fn a_registry_that_fits_is_listed_whole_in_the_shape_an_older_shim_reads() {
    let dir = tempfile::tempdir().unwrap();
    // As many residents as the host this was measured on, with short names.
    let name_of = |index: usize| format!("Resident {index}");
    let ids = seed_directory(dir.path(), 136, name_of, false);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");

    let raw = list_raw(&cp, &mut planner, "whole", None);
    assert!(
        raw.get("next").is_none(),
        "a list that fits has no next: {raw}"
    );
    let PrePagingResponse::Residents { residents } =
        serde_json::from_value(raw).expect("an older shim parses a list that fits");
    let names: Vec<String> = residents.into_iter().map(|row| row.name).collect();
    assert_eq!(names, names_in_id_order(&ids, name_of));

    // The older shape is strict: it is what refuses a page, so it must not be
    // sent one for a list it could have read whole.
    let paged = serde_json::to_value(McpResponse::Residents {
        residents: Vec::new(),
        next: Some("resident-0001".into()),
    })
    .unwrap();
    assert!(serde_json::from_value::<PrePagingResponse>(paged).is_err());
}

#[test]
fn a_list_beyond_the_byte_bound_pages_through_the_bridge_in_id_order() {
    let dir = tempfile::tempdir().unwrap();
    let ids = seed_directory(dir.path(), 100, large_name, true);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let planner_shim = testing::connect_shim(&cp, "planner");
    let relay = coordinator_relay_socket(dir.path(), "p.sock");
    // One relay request per page at most. The thread is left blocked in
    // `accept` once the walk ends.
    let _server = serve_cp_mcp_bridge(
        &relay,
        "planner".into(),
        Arc::clone(&cp),
        planner_shim,
        ids.len(),
    );
    let mut planner = StdioMcpClient::spawn(&relay);

    let mut listed = Vec::new();
    let mut pages = 0;
    let mut after: Option<String> = None;
    loop {
        let arguments = match &after {
            None => serde_json::json!({}),
            Some(after) => serde_json::json!({ "after": after }),
        };
        let answer = planner.call_tool(&format!("page-{pages}"), "list_residents", arguments);
        assert!(answer.get("error").is_none(), "{answer}");
        assert!(answer["result"].get("isError").is_none(), "{answer}");
        let text = response_text(&answer);
        assert!(
            serde_json::to_string(text).unwrap().len()
                <= tunel_cp::adapter::MAX_RESIDENT_PAGE_BYTES,
            "page {pages} is over the byte bound as a tool result"
        );
        let page: serde_json::Value = serde_json::from_str(text).unwrap();
        // A page is an object with `next`; the last part, which fits, is the
        // bare array a whole list has always been.
        let (rows, next) = match &page {
            serde_json::Value::Array(rows) => (rows.clone(), None),
            object => (
                object["residents"].as_array().unwrap().clone(),
                Some(object["next"].as_str().unwrap().to_owned()),
            ),
        };
        assert!(!rows.is_empty(), "every page makes progress");
        listed.extend(
            rows.iter()
                .map(|row| row["name"].as_str().unwrap().to_owned()),
        );
        pages += 1;
        match next {
            Some(next) => after = Some(next),
            None => break,
        }
        assert!(pages <= ids.len(), "the walk never ended");
    }
    assert!(pages > 1, "the list was beyond one answer");
    assert_eq!(listed, names_in_id_order(&ids, large_name));
    planner.finish();
}

#[test]
fn a_stale_cursor_continues_after_its_place_and_an_invalid_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ids = seed_directory(dir.path(), 100, large_name, true);
    let cfg = CpBuilder::new(dir.path()).config();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");

    let (first, next) = residents_page(list_page(&cp, &mut planner, "first", None));
    let next = next.expect("a second page");
    let cut = first.len();
    assert_eq!(
        next,
        ids[cut - 1],
        "the cursor is the last id the page carried"
    );
    // The row the cursor points after, and the row that would have opened the
    // next page, are both removed before the walk goes on.
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        assert!(registry.remove(&ids[cut - 1]).unwrap());
        assert!(registry.remove(&ids[cut]).unwrap());
    }
    let mut rest = Vec::new();
    let mut after = Some(next);
    let mut pages = 0;
    while let Some(cursor) = after {
        let (names, next) = residents_page(list_page(
            &cp,
            &mut planner,
            &format!("rest-{pages}"),
            Some(&cursor),
        ));
        rest.extend(names);
        after = next;
        pages += 1;
        assert!(pages <= ids.len(), "the walk never ended");
    }
    assert_eq!(
        rest,
        names_in_id_order(&ids[cut + 1..], large_name),
        "the walk resumes at the first surviving row"
    );

    for invalid in ["", "not a cursor", "resident\"0001"] {
        let response = list_page(&cp, &mut planner, "invalid", Some(invalid));
        let McpResponse::CoordinatorMessage {
            outcome, detail, ..
        } = response
        else {
            panic!("an invalid cursor {invalid:?} was answered {response:?}");
        };
        assert_eq!(outcome, tunel_cp::message_journal::MessageOutcome::Refused);
        assert!(
            detail.unwrap().contains("cursor"),
            "the refusal names the cursor"
        );
    }
}

#[test]
fn bound_ordinary_recipient_gets_only_reply_tool_and_can_reply_to_coordinator() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    for (id, name, coordinator) in [
        ("planner", "Planner", true),
        ("worker", "Implementer", false),
        ("unrelated", "Observer", false),
    ] {
        registry
            .insert(record(
                id,
                name,
                proto::harness::Harness::Codex,
                coordinator,
                dir.path(),
            ))
            .unwrap();
    }
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    let mut unrelated = testing::connect_shim(&cp, "unrelated");

    for (id, stream) in [("worker", &mut worker), ("unrelated", &mut unrelated)] {
        testing::deliver_registered_shim_message(
            &cp,
            ShimToCp::McpRequest {
                model_id: id.into(),
                request_id: format!("tools-before-{id}"),
                request: McpRequest::ListTools,
            },
        )
        .unwrap();
        let response: serde_json::Value =
            serde_json::from_str(&read_line(stream).unwrap()).unwrap();
        let tools = response["response"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|tool| tool["name"] == "reply_message"));
        assert!(!tools.iter().any(|tool| tool["name"] == "list_residents"));
        assert!(!tools.iter().any(|tool| tool["name"] == "send_message"));
    }

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-bound-message".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Please inspect the parser.".into(),
            },
        },
    )
    .unwrap();
    let line = read_line(&mut worker).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("expected coordinator message");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let send_result: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let exchange_id = send_result["response"]["exchange_id"]
        .as_str()
        .unwrap()
        .to_owned();

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "worker".into(),
            request_id: "tools-after-binding".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "reply_message"));
    assert!(!tools.iter().any(|tool| tool["name"] == "list_residents"));
    assert!(!tools.iter().any(|tool| tool["name"] == "send_message"));

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "unrelated".into(),
            request_id: "tools-unrelated-after-binding".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut unrelated).unwrap()).unwrap();
    assert!(response["response"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "reply_message"));

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "worker".into(),
            request_id: "reply-bound-exchange".into(),
            request: McpRequest::ReplyMessage {
                exchange_id,
                text: "The parser issue is in the token boundary.".into(),
            },
        },
    )
    .unwrap();
    let line = read_line(&mut planner).unwrap();
    let CpToShim::ResidentMessage {
        message_id, text, ..
    } = serde_json::from_str(&line).unwrap()
    else {
        panic!("expected reply to reach its bound coordinator");
    };
    assert!(text.contains("The parser issue is in the token boundary."));
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "planner".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let reply_result: serde_json::Value =
        serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    assert_eq!(reply_result["response"]["outcome"], "harness-accepted");
}

#[test]
fn mcp_bridge_reply_tool_is_stable_but_exchange_authority_is_still_bound() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    for (id, name, coordinator) in [
        ("planner", "Planner", true),
        ("worker", "Implementer", false),
        ("unrelated", "Observer", false),
    ] {
        registry
            .insert(record(
                id,
                name,
                proto::harness::Harness::Codex,
                coordinator,
                dir.path(),
            ))
            .unwrap();
    }
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner_shim = testing::connect_shim(&cp, "planner");
    let mut worker_shim = testing::connect_shim(&cp, "worker");
    let unrelated_shim = testing::connect_shim(&cp, "unrelated");
    testing::set_resident_state(&cp, "worker", ResidentState::Starting).unwrap();
    let planner_relay = coordinator_relay_socket(dir.path(), "p.sock");
    let worker_relay = coordinator_relay_socket(dir.path(), "w.sock");
    let unrelated_relay = coordinator_relay_socket(dir.path(), "u.sock");
    let planner_server = serve_cp_mcp_bridge(
        &planner_relay,
        "planner".into(),
        Arc::clone(&cp),
        planner_shim.try_clone().unwrap(),
        2,
    );
    let worker_server = serve_cp_mcp_bridge(
        &worker_relay,
        "worker".into(),
        Arc::clone(&cp),
        worker_shim.try_clone().unwrap(),
        3,
    );
    let unrelated_server = serve_cp_mcp_bridge(
        &unrelated_relay,
        "unrelated".into(),
        Arc::clone(&cp),
        unrelated_shim.try_clone().unwrap(),
        2,
    );
    let mut planner = StdioMcpClient::spawn(&planner_relay);
    let mut worker = StdioMcpClient::spawn(&worker_relay);
    let mut unrelated = StdioMcpClient::spawn(&unrelated_relay);

    let planner_tools = planner.list_tools("planner-tools-before");
    let worker_tools = worker.list_tools("worker-tools-before");
    let unrelated_tools = unrelated.list_tools("unrelated-tools-before");
    for tools in [&planner_tools, &worker_tools, &unrelated_tools] {
        let names: Vec<_> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"reply_message"));
    }
    let worker_names: Vec<_> = worker_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(!worker_names.contains(&"list_residents"));
    assert!(!worker_names.contains(&"send_message"));

    assert_eq!(
        testing::resident_record(&cp, "worker")
            .unwrap()
            .unwrap()
            .state,
        ResidentState::Starting,
        "tool discovery must not depend on startup promotion"
    );
    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let exchange_path = tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir);
    let trace =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap();
    let before_trace_counts: Vec<_> = ["planner", "worker", "unrelated"]
        .map(|id| {
            trace
                .range(&format!("trace/{id}"), 0, u64::MAX)
                .unwrap()
                .len()
        })
        .into();
    let guessed_reply = worker.call_tool(
        "worker-guessed-exchange-while-starting",
        "reply_message",
        serde_json::json!({
            "exchange_id":"not-a-bound-exchange",
            "text":"This must not create authority while starting."
        }),
    );
    let refused: serde_json::Value = serde_json::from_str(response_text(&guessed_reply)).unwrap();
    assert_eq!(refused["outcome"], "refused");
    assert!(refused["message_id"].is_null());
    assert!(!journal_path.exists());
    assert!(!exchange_path.exists());
    let after_trace_counts: Vec<_> = ["planner", "worker", "unrelated"]
        .map(|id| {
            trace
                .range(&format!("trace/{id}"), 0, u64::MAX)
                .unwrap()
                .len()
        })
        .into();
    assert_eq!(after_trace_counts, before_trace_counts);
    assert_no_shim_message(&planner_shim);
    assert_no_shim_message(&worker_shim);
    assert_no_shim_message(&unrelated_shim);

    testing::set_resident_state(&cp, "worker", ResidentState::Running).unwrap();

    let planner_send = thread::spawn(move || {
        let result = planner.call_tool(
            "planner-send",
            "send_message",
            serde_json::json!({
                "to":"Implementer",
                "text":"Please check the coordinator reply route."
            }),
        );
        (planner, result)
    });
    let dispatched = read_line(&mut worker_shim).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = serde_json::from_str(&dispatched).unwrap()
    else {
        panic!("expected coordinator input on the connected worker shim");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let (planner, send_rpc) = planner_send.join().unwrap();
    let send_result: serde_json::Value = serde_json::from_str(response_text(&send_rpc)).unwrap();
    assert_eq!(send_result["outcome"], "harness-accepted");
    let exchange_id = send_result["exchange_id"].as_str().unwrap().to_owned();

    let worker_reply = thread::spawn(move || {
        let result = worker.call_tool(
            "worker-reply-without-relist",
            "reply_message",
            serde_json::json!({
                "exchange_id":exchange_id,
                "text":"Replying through the same MCP session."
            }),
        );
        (worker, result)
    });
    let reply_dispatch = read_line(&mut planner_shim).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } =
        serde_json::from_str(&reply_dispatch).unwrap()
    else {
        panic!("expected bound reply on the connected coordinator shim");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "planner".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let (worker, reply_rpc) = worker_reply.join().unwrap();
    let reply_result: serde_json::Value = serde_json::from_str(response_text(&reply_rpc)).unwrap();
    assert_eq!(reply_result["outcome"], "harness-accepted");

    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let before_count = before["messages"].as_array().unwrap().len();
    let store =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap();
    let before_projection_counts: Vec<_> = ["planner", "worker", "unrelated"]
        .map(|id| {
            store
                .range(&format!("trace/{id}"), 0, u64::MAX)
                .unwrap()
                .len()
        })
        .into();
    let guessed_reply = unrelated.call_tool(
        "unrelated-guessed-exchange",
        "reply_message",
        serde_json::json!({
            "exchange_id":send_result["exchange_id"],
            "text":"This resident is not the bound recipient."
        }),
    );
    let refused: serde_json::Value = serde_json::from_str(response_text(&guessed_reply)).unwrap();
    assert_eq!(refused["outcome"], "refused");
    assert!(refused["message_id"].is_null());
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(after["messages"].as_array().unwrap().len(), before_count);
    let after_projection_counts: Vec<_> = ["planner", "worker", "unrelated"]
        .map(|id| {
            store
                .range(&format!("trace/{id}"), 0, u64::MAX)
                .unwrap()
                .len()
        })
        .into();
    assert_eq!(after_projection_counts, before_projection_counts);
    assert_no_shim_message(&planner_shim);
    assert_no_shim_message(&worker_shim);
    assert_no_shim_message(&unrelated_shim);

    planner.finish();
    worker.finish();
    unrelated.finish();
    planner_server.join().unwrap();
    worker_server.join().unwrap();
    unrelated_server.join().unwrap();
}

#[test]
fn failure_after_journal_append_has_no_orphan_exchange_and_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
    let cp = builder.bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    testing::inject_coordinator_fault(&cp, testing::CoordinatorFault::AfterMessageJournalAppend);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-crash-gap".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "This must not gain orphan reply authority.".into(),
            },
        },
    )
    .unwrap();

    worker
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut line = String::new();
    let dispatch = BufReader::new(worker.try_clone().unwrap()).read_line(&mut line);
    if let Ok(count) = dispatch {
        if count > 0 {
            let CpToShim::ResidentMessage { message_id, .. } =
                serde_json::from_str::<CpToShim>(&line).unwrap()
            else {
                panic!("unexpected message at crash barrier: {line}");
            };
            testing::deliver_registered_shim_message(
                &cp,
                ShimToCp::ResidentMessageOutcome {
                    model_id: "worker".into(),
                    message_id: message_id.clone(),
                    request_id: message_id,
                    outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
                },
            )
            .unwrap();
        }
    }
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let exchange_id = response["response"]["exchange_id"]
        .as_str()
        .expect("durable journal failure responses retain correlation ids")
        .to_owned();
    let message_id = response["response"]["message_id"]
        .as_str()
        .expect("durable journal failure responses retain correlation ids")
        .to_owned();

    assert!(
        dispatch.is_err(),
        "a pre-commit failure must not dispatch text"
    );
    assert_eq!(response["response"]["outcome"], "refused");
    drop(worker);
    drop(planner);
    drop(cp);
    let exchange_store = tunel_cp::exchange::ExchangeRegistry::open(&cfg.store_dir).unwrap();
    assert!(exchange_store.get(&exchange_id).unwrap().is_none());
    let journal = tunel_cp::message_journal::MessageJournal::open(&cfg.store_dir).unwrap();
    assert_eq!(
        journal.get(&message_id).unwrap().unwrap().outcome,
        tunel_cp::message_journal::MessageOutcome::Refused
    );
    drop(journal);
    drop(exchange_store);

    let restarted = rebind::wait(|| rebind::probe(&cfg, builder.try_bind()));
    let worker = testing::connect_shim(&restarted, "worker");
    assert_no_shim_message(&worker);
}

#[test]
fn failure_after_exchange_commit_recovers_projections_without_redispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
    let cp = builder.bind();
    let planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    testing::inject_coordinator_fault(&cp, testing::CoordinatorFault::AfterExchangeCommit);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-after-commit-gap".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Recover typed projections, never the dispatch.".into(),
            },
        },
    )
    .unwrap();

    assert!(testing::wait_for_inbound_workers(&cp));
    worker
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut line = String::new();
    let dispatch = BufReader::new(worker.try_clone().unwrap()).read_line(&mut line);
    if let Ok(count) = dispatch {
        if count > 0 {
            let CpToShim::ResidentMessage { message_id, .. } =
                serde_json::from_str::<CpToShim>(&line).unwrap()
            else {
                panic!("unexpected message at commit barrier: {line}");
            };
            testing::deliver_registered_shim_message(
                &cp,
                ShimToCp::ResidentMessageOutcome {
                    model_id: "worker".into(),
                    message_id: message_id.clone(),
                    request_id: message_id,
                    outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
                },
            )
            .unwrap();
        }
    }
    assert!(
        dispatch.is_err(),
        "failure before projections must be pre-dispatch"
    );
    // The injected worker crash must leave the sender without an outcome.
    assert_no_shim_message(&planner);
    drop(worker);
    drop(planner);
    drop(cp);

    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let pending_messages: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let message_id = pending_messages["messages"][0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let exchange_id = pending_messages["messages"][0]["exchange_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut message_store =
        tunel_cp::message_journal::MessageJournal::open(&cfg.store_dir).unwrap();
    let pending = message_store.get(&message_id).unwrap().unwrap();
    assert_eq!(
        pending.outcome,
        tunel_cp::message_journal::MessageOutcome::Pending
    );
    let deadline_ms = pending.created_at_ms
        + tunel_cp::message_journal::MESSAGE_OUTCOME_DEADLINE.as_millis() as u64;
    let exchange_path = tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir);
    let bindings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(exchange_path).unwrap()).unwrap();
    let binding = bindings["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|binding| binding["exchange_id"] == exchange_id)
        .unwrap();
    assert_eq!(binding["message_id"], message_id);
    message_store.reconciliation_work(deadline_ms).unwrap();
    assert_eq!(
        message_store.get(&message_id).unwrap().unwrap().outcome,
        tunel_cp::message_journal::MessageOutcome::Refused,
        "the crash came before dispatch started, so the text is known unsent"
    );
    drop(message_store);

    let restarted = rebind::wait(|| rebind::probe(&cfg, builder.try_bind()));
    let worker = testing::connect_shim(&restarted, "worker");
    assert_no_shim_message(&worker);
    let store =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap();
    for participant in ["planner", "worker"] {
        let frames = store
            .range(&format!("trace/{participant}"), 0, u64::MAX)
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().any(|frame| {
            frame.body.as_ref().unwrap()["message_id"] == message_id
                && frame.body.as_ref().unwrap()["stage"] == "pending"
        }));
        assert!(frames.iter().any(|frame| {
            frame.body.as_ref().unwrap()["message_id"] == message_id
                && frame.body.as_ref().unwrap()["stage"] == "refused"
        }));
    }
}

#[test]
fn post_socket_persistence_ambiguity_returns_unknown_with_ids_and_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
    let cp = builder.bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    testing::inject_coordinator_fault(&cp, testing::CoordinatorFault::AfterMessageSocketWrite);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-post-socket-failure".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "The bytes crossed; do not claim refusal.".into(),
            },
        },
    )
    .unwrap();
    let line = read_line(&mut worker).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("unexpected post-socket message: {line}");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id.clone(),
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["message_id"], message_id);
    assert_eq!(response["response"]["outcome"], "unknown");
    drop(worker);
    drop(planner);
    drop(cp);
    let journal = tunel_cp::message_journal::MessageJournal::open(&cfg.store_dir).unwrap();
    assert_eq!(
        journal.get(&message_id).unwrap().unwrap().outcome,
        tunel_cp::message_journal::MessageOutcome::Unknown
    );
    drop(journal);

    let restarted = rebind::wait(|| rebind::probe(&cfg, builder.try_bind()));
    let worker = testing::connect_shim(&restarted, "worker");
    assert_no_shim_message(&worker);
}

#[test]
fn projection_failure_after_durable_transport_transition_does_not_become_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    testing::inject_coordinator_fault(
        &cp,
        testing::CoordinatorFault::ProjectionAfterDurableOutcome,
    );
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-projection-failure".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Projection may recover, but delivery is not refused.".into(),
            },
        },
    )
    .unwrap();
    let line = read_line(&mut worker).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("unexpected message: {line}");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id.clone(),
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["message_id"], message_id);
    assert_eq!(response["response"]["outcome"], "harness-accepted");
}

#[test]
fn disconnected_target_is_refused_before_exchange_or_message_claim() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::ClaudeCode,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-disconnected".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Do not persist this attempt.".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    assert!(!tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir).exists());
}

#[test]
fn stopped_target_is_refused_before_exchange_or_message_claim() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir.path(),
        ))
        .unwrap();
    let mut worker = record(
        "worker",
        "Implementer",
        proto::harness::Harness::ClaudeCode,
        false,
        dir.path(),
    );
    worker.state = ResidentState::Stopped;
    registry.insert(worker).unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let stopped = testing::connect_shim(&cp, "worker");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-stopped".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "A stopped resident is not queued for later.".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    assert!(!tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir).exists());
    assert_no_shim_message(&stopped);
}

#[test]
fn retirement_recovers_survivor_unknown_projection_after_control_retirement_crash() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(TestLauncher));
    let cp = builder.bind();
    let planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    testing::inject_coordinator_fault(&cp, testing::CoordinatorFault::AfterExchangeCommit);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-before-retirement-crash".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Must not be redispatched by retirement recovery.".into(),
            },
        },
    )
    .unwrap();
    assert!(testing::wait_for_inbound_workers(&cp));
    testing::drop_shim(&cp, "worker");
    testing::set_resident_state(&cp, "worker", ResidentState::Stopped).unwrap();
    testing::inject_coordinator_fault(
        &cp,
        testing::CoordinatorFault::AfterRetirementControlRetired,
    );

    assert!(testing::forget_resident(&cp, "worker").is_err());
    // Wait for EOF from the daemon's close rather than inferring nondelivery from a short
    // timeout.
    worker.set_read_timeout(Some(WAIT)).unwrap();
    let mut line = String::new();
    assert_eq!(
        BufReader::new(worker.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap(),
        0,
        "retirement recovery must never replay message text"
    );
    drop(worker);
    drop(planner);
    drop(cp);

    let reopened = rebind::wait(|| rebind::probe(&cfg, builder.try_bind()));
    assert!(testing::resident_record(&reopened, "worker")
        .unwrap()
        .is_none());
    let retirement: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(retirement["retirements"][0]["phase"], "Forgotten");

    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::message_journal::MessageJournal::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    let message = &journal["messages"][0];
    assert_eq!(message["outcome"], "unknown");
    let message_id = message["message_id"].as_str().unwrap();

    let trace =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap();
    assert!(!trace.channel_path("trace/worker").exists());
    let planner_frames = trace.range("trace/planner", 0, u64::MAX).unwrap();
    for stage in ["pending", "unknown"] {
        let matching = planner_frames
            .iter()
            .filter(|frame| {
                frame.body.as_ref().is_some_and(|body| {
                    body["subtype"] == "coordinator_message"
                        && body["message_id"] == message_id
                        && body["stage"] == stage
                })
            })
            .count();
        assert_eq!(
            matching, 1,
            "survivor must have exactly one {stage} projection"
        );
    }
    let exchanges: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::exchange::ExchangeRegistry::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(exchanges["bindings"].as_array().unwrap().is_empty());
    assert!(exchanges["forgotten_participants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|participant| participant == "worker"));
}

#[test]
fn forget_waits_for_selected_projector_then_deletes_without_resurrection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::ClaudeCode,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::Codex,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    let (selected, release) = testing::pause_next_coordinator_projection(&cp);
    let routing_cp = cp.clone();
    let route = thread::spawn(move || {
        testing::deliver_registered_shim_message(
            &routing_cp,
            ShimToCp::McpRequest {
                model_id: "planner".into(),
                request_id: "send-racing-forget".into(),
                request: McpRequest::SendMessage {
                    to: "Implementer".into(),
                    text: "Projection selected before forget.".into(),
                },
            },
        )
        .unwrap();
    });
    selected.wait();

    testing::drop_shim(&cp, "worker");
    testing::set_resident_state(&cp, "worker", ResidentState::Stopped).unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let forgetting_cp = cp.clone();
    let forget = thread::spawn(move || {
        started_tx.send(()).unwrap();
        testing::forget_resident(&forgetting_cp, "worker")
    });
    started_rx.recv_timeout(WAIT).unwrap();
    // Use an observation window because forget emits no signal while blocked behind
    // projection.
    window(
        Duration::from_millis(30),
        "the forget reaches the projection",
    );
    release.wait();

    route.join().unwrap();
    assert_eq!(forget.join().unwrap().unwrap(), "forgotten");
    assert!(testing::resident_record(&cp, "worker").unwrap().is_none());
    testing::reconcile_coordinator_messages(&cp).unwrap();
    let worker_trace =
        tunel_cp::store::TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES)
            .unwrap()
            .channel_path("trace/worker");
    assert!(!worker_trace.exists());
    assert!(testing::wait_for_inbound_workers(&cp));
    let exchange_path = tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir);
    let exchanges: serde_json::Value =
        serde_json::from_slice(&std::fs::read(exchange_path).unwrap()).unwrap();
    assert!(exchanges["bindings"].as_array().unwrap().is_empty());
    assert!(exchanges["forgotten_participants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|participant| participant == "worker"));
    // Wait for EOF from the daemon's close rather than inferring nondelivery from a short
    // timeout.
    worker.set_read_timeout(Some(WAIT)).unwrap();
    let mut line = String::new();
    assert_eq!(
        BufReader::new(worker.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap(),
        0,
        "a stale target connection received text during forget"
    );
    drop(planner);
    drop(worker);
}

#[test]
fn no_correlated_harness_reaction_reconciles_unknown_and_ignores_late_success() {
    assert!(
        !tunel_cp::mcp::claude_correlated_echo_acceptance_enabled(None),
        "the integration recipient uses the current default-off Claude echo gate"
    );
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::ClaudeCode,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send-unanswered".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "The harness will not answer this one.".into(),
            },
        },
    )
    .unwrap();
    let dispatched: CpToShim = serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = dispatched else {
        panic!("unexpected target command: {dispatched:?}");
    };

    let journal_path = tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir);
    let before_late_success = wait("the message to be durably transport-accepted", || {
        let snapshot: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
        let accepted = snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["message_id"] == message_id && entry["outcome"] == "transport-accepted"
            });
        Ok(accepted.then_some(snapshot))
    });
    let durable = before_late_success["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .unwrap();
    assert_eq!(durable["outcome"], "transport-accepted");
    let durable_deadline_ms = durable["created_at_ms"].as_u64().unwrap()
        + tunel_cp::message_journal::MESSAGE_OUTCOME_DEADLINE.as_millis() as u64;
    testing::reconcile_coordinator_messages_at(&cp, durable_deadline_ms).unwrap();

    let response_line = read_line(&mut planner).expect("deadline reconciliation wakes the sender");
    let response: serde_json::Value = serde_json::from_str(&response_line).unwrap();
    assert_eq!(response["response"]["outcome"], "unknown");
    assert_eq!(response["response"]["message_id"], message_id);
    assert!(response["response"]["exchange_id"].as_str().is_some());

    let after_deadline: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let expired = after_deadline["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .unwrap();
    assert_eq!(expired["outcome"], "unknown");

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id.clone(),
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let entry = journal["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .unwrap();
    assert_eq!(entry["outcome"], "unknown");
    assert!(entry["outcome_history"]
        .as_array()
        .unwrap()
        .iter()
        .all(|transition| transition["outcome"] != "harness-accepted"));
}

#[test]
fn native_target_route_refuses_instead_of_falling_back_to_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir.path(),
        ))
        .unwrap();
    let key = tunel_cp::native::NativeKey {
        execution_owner_id: "planner".into(),
        harness_session_id: registry.get("planner").unwrap().session_id.clone().unwrap(),
        native_agent_id: "native-agent".into(),
    };
    let store = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    store
        .bind_metadata(
            key.clone(),
            &key.harness_session_id,
            Some("Native analyst".into()),
            None,
            1,
        )
        .unwrap();
    drop(store);
    let (native_id, _) = registry
        .adopt_native(
            key,
            tunel_cp::registry::NativeObservation {
                scope: proto::payload::NativeExecutionScope::Unknown,
                state: proto::payload::NativeState::Unknown,
                capabilities: Default::default(),
                display_name_hint: Some("Native analyst".into()),
                reported_cwd: None,
                new_activation: false,
            },
            |_| tunel_cp::registry::NativeAdmission::Allowed,
        )
        .unwrap();
    drop(registry);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let native = testing::connect_shim(&cp, &native_id);
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "native-route".into(),
            request: McpRequest::SendMessage {
                to: "Native analyst".into(),
                text: "This must not be delivered to the owner instead.".into(),
            },
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "refused");
    assert!(response["response"].get("message_id").is_none());
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    assert!(!tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir).exists());
    assert_no_shim_message(&native);
}

#[test]
fn stale_coordinator_shim_epoch_cannot_claim_or_dispatch_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record(
            "planner",
            "Planner",
            proto::harness::Harness::Codex,
            true,
            dir.path(),
        ))
        .unwrap();
    registry
        .insert(record(
            "worker",
            "Implementer",
            proto::harness::Harness::ClaudeCode,
            false,
            dir.path(),
        ))
        .unwrap();
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let stale_planner = testing::connect_shim(&cp, "planner");
    let worker = testing::connect_shim(&cp, "worker");
    let stale_epoch = testing::shim_epoch(&cp, "planner").unwrap();
    let current_planner = testing::connect_shim(&cp, "planner");
    assert_ne!(testing::shim_epoch(&cp, "planner"), Some(stale_epoch));

    testing::deliver_shim_message_at_epoch(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "stale-send".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "An old owner epoch cannot dispatch.".into(),
            },
        },
        stale_epoch,
    )
    .unwrap();
    assert_no_shim_message(&worker);
    assert_no_shim_message(&current_planner);
    drop(stale_planner);
    assert!(!tunel_cp::exchange::ExchangeRegistry::path_under_store(&cfg.store_dir).exists());
    assert!(!tunel_cp::message_journal::MessageJournal::path_under_store(&cfg.store_dir).exists());
}

#[test]
fn only_the_bound_recipient_can_reply_and_reply_routes_back_to_the_coordinator() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    for (id, name, coordinator) in [
        ("planner", "Planner", true),
        ("worker", "Implementer", false),
        ("attacker", "Observer", false),
    ] {
        registry
            .insert(record(
                id,
                name,
                proto::harness::Harness::Codex,
                coordinator,
                dir.path(),
            ))
            .unwrap();
    }
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");
    let mut attacker = testing::connect_shim(&cp, "attacker");

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Please report back.".into(),
            },
        },
    )
    .unwrap();
    let first: CpToShim = serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = first else {
        panic!("expected coordinator delivery, got {first:?}");
    };
    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::message_journal::MessageJournal::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    let exchange_id = journal["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .unwrap()["exchange_id"]
        .as_str()
        .unwrap()
        .to_owned();
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id.clone(),
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let _ = read_line(&mut planner).unwrap();

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "attacker".into(),
            request_id: "forged-reply".into(),
            request: McpRequest::ReplyMessage {
                exchange_id: exchange_id.clone(),
                text: "I am not the recipient.".into(),
            },
        },
    )
    .unwrap();
    let refused: serde_json::Value =
        serde_json::from_str(&read_line(&mut attacker).unwrap()).unwrap();
    assert_eq!(refused["response"]["outcome"], "refused");
    assert!(refused["response"].get("message_id").is_none());
    assert_no_shim_message(&planner);

    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "worker".into(),
            request_id: "reply".into(),
            request: McpRequest::ReplyMessage {
                exchange_id,
                text: "The parser fix is ready.".into(),
            },
        },
    )
    .unwrap();
    let reply: CpToShim = serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let CpToShim::ResidentMessage {
        message_id,
        request_id,
        text,
    } = reply
    else {
        panic!("expected coordinator reply, got {reply:?}");
    };
    assert_eq!(message_id, request_id);
    assert!(text.contains("The parser fix is ready."));
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "planner".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        },
    )
    .unwrap();
    let response: serde_json::Value =
        serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    assert_eq!(response["response"]["outcome"], "harness-accepted");
}

/// With correlated Claude echo acceptance disabled, the shim reports `Delivered` after writing
/// text, without claiming the harness read it. Return that outcome promptly for both a send to
/// a Claude resident and a reply to a Claude coordinator rather than waiting for `Unknown` at
/// the deadline.
#[test]
fn a_claude_recipient_reports_delivered_and_the_sender_hears_it_at_once() {
    const DELIVERED_DETAIL: &str = "delivered to the session; Claude does not confirm it read it";
    let prompt = tunel_cp::message_journal::MESSAGE_OUTCOME_DEADLINE / 4;

    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    for (id, name, coordinator) in [
        ("planner", "Planner", true),
        ("worker", "Implementer", false),
    ] {
        registry
            .insert(record(
                id,
                name,
                proto::harness::Harness::ClaudeCode,
                coordinator,
                dir.path(),
            ))
            .unwrap();
    }
    drop(registry);
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut planner = testing::connect_shim(&cp, "planner");
    let mut worker = testing::connect_shim(&cp, "worker");

    let started = std::time::Instant::now();
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "planner".into(),
            request_id: "send".into(),
            request: McpRequest::SendMessage {
                to: "Implementer".into(),
                text: "Please report back.".into(),
            },
        },
    )
    .unwrap();
    let first: CpToShim = serde_json::from_str(&read_line(&mut worker).unwrap()).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = first else {
        panic!("expected coordinator delivery, got {first:?}");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "worker".into(),
            message_id: message_id.clone(),
            request_id: message_id.clone(),
            outcome: tunel_cp::adapter::ResidentMessageOutcome::Delivered,
        },
    )
    .unwrap();
    let sent: serde_json::Value = serde_json::from_str(
        &read_line(&mut planner).expect("the sender hears the outcome promptly"),
    )
    .unwrap();
    assert!(
        started.elapsed() < prompt,
        "the sender waited {:?}",
        started.elapsed()
    );
    assert_eq!(sent["response"]["status"], "coordinator_message");
    assert_eq!(sent["response"]["outcome"], "delivered");
    assert_eq!(sent["response"]["detail"], DELIVERED_DETAIL);
    assert_eq!(sent["response"]["message_id"], message_id.as_str());
    let exchange_id = sent["response"]["exchange_id"].as_str().unwrap().to_owned();

    let journal = || -> serde_json::Value {
        serde_json::from_slice(
            &std::fs::read(tunel_cp::message_journal::MessageJournal::path_under_store(
                &cfg.store_dir,
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let durable = journal()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message_id"] == message_id)
        .unwrap()["outcome"]
        .clone();
    assert_eq!(durable, "delivered");

    let started = std::time::Instant::now();
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: "worker".into(),
            request_id: "reply".into(),
            request: McpRequest::ReplyMessage {
                exchange_id,
                text: "The parser fix is ready.".into(),
            },
        },
    )
    .unwrap();
    let reply: CpToShim = serde_json::from_str(&read_line(&mut planner).unwrap()).unwrap();
    let CpToShim::ResidentMessage { message_id, .. } = reply else {
        panic!("expected coordinator reply, got {reply:?}");
    };
    testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::ResidentMessageOutcome {
            model_id: "planner".into(),
            message_id: message_id.clone(),
            request_id: message_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::Delivered,
        },
    )
    .unwrap();
    let replied: serde_json::Value = serde_json::from_str(
        &read_line(&mut worker).expect("the replier hears the outcome promptly"),
    )
    .unwrap();
    assert!(
        started.elapsed() < prompt,
        "the replier waited {:?}",
        started.elapsed()
    );
    assert_eq!(replied["response"]["outcome"], "delivered");
    assert_eq!(replied["response"]["detail"], DELIVERED_DETAIL);
}

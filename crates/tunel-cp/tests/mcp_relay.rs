use proto::testing::{try_wait, window};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use tunel_cp::adapter::{McpRequest, McpResponse};
use tunel_cp::mcp::{self, RelayReply, RelayRequest};

const LINE_LIMIT: usize = 48 * 1024;

#[test]
fn measured_claude_mcp_contract_admits_the_private_surface() {
    assert!(mcp::resident_mcp_enabled(
        proto::harness::Harness::ClaudeCode,
        true,
        false
    ));
    assert!(!mcp::resident_mcp_enabled(
        proto::harness::Harness::ClaudeCode,
        false,
        false
    ));
}

fn request_with_line_len(limit: usize, request_id: &str) -> McpRequest {
    let mut request = RelayRequest {
        request_id: request_id.into(),
        request: McpRequest::LaunchResident {
            name: "child".into(),
            harness: proto::harness::Harness::Codex,
            dir: "/srv/p".into(),
            prompt: String::new(),
        },
    };
    let base_len = serde_json::to_vec(&request).unwrap().len() + 1;
    let McpRequest::LaunchResident { prompt, .. } = &mut request.request else {
        unreachable!()
    };
    *prompt = "x".repeat(limit - base_len);
    assert_eq!(serde_json::to_vec(&request).unwrap().len() + 1, limit);
    request.request
}

fn start_reply_peer(socket: &Path, response_line_len: usize) -> thread::JoinHandle<Option<usize>> {
    let listener = UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let accepted = try_wait("a relay client to connect", || match listener.accept() {
            Ok(connection) => Ok(Some(connection)),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => panic!("accept relay client: {error}"),
        });
        let Ok((stream, _)) = accepted else {
            return None;
        };
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = Vec::new();
        reader.read_until(b'\n', &mut request_line).unwrap();
        let request: RelayRequest = serde_json::from_slice(&request_line).unwrap();
        let response = McpResponse::Unsupported {
            detail: "x".repeat(response_detail_len(&request.request_id, response_line_len)),
        };
        let reply = RelayReply {
            request_id: request.request_id,
            response,
        };
        let mut encoded = serde_json::to_vec(&reply).unwrap();
        encoded.push(b'\n');
        assert_eq!(encoded.len(), response_line_len);
        let mut writer = stream;
        writer.write_all(&encoded).unwrap();
        Some(request_line.len())
    })
}

fn response_detail_len(request_id: &str, target: usize) -> usize {
    let empty = RelayReply {
        request_id: request_id.into(),
        response: McpResponse::Unsupported {
            detail: String::new(),
        },
    };
    target - serde_json::to_vec(&empty).unwrap().len() - 1
}

fn socket_path(test: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(format!("{test}.sock"));
    (dir, socket)
}

#[test]
fn a_peer_cannot_extend_a_relay_line_deadline_by_dripping_bytes() {
    use std::os::unix::net::UnixStream;

    let (stream, mut peer) = UnixStream::pair().unwrap();
    let dripper = thread::spawn(move || {
        // A byte every 35 ms for about 650 ms: far past the 180 ms deadline.
        for _ in 0..19 {
            if peer.write_all(b"x").is_err() {
                return;
            }
            window(Duration::from_millis(35), "the gap between dripped bytes");
        }
        let _ = peer.shutdown(std::net::Shutdown::Write);
    });
    let began = Instant::now();
    let deadline = began + Duration::from_millis(180);
    let result = mcp::read_bounded_line_until(&mut BufReader::new(stream), 4096, deadline);

    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(began.elapsed() >= Duration::from_millis(150));
    assert!(began.elapsed() < Duration::from_millis(400));
    dripper.join().unwrap();
}

fn fake_codex_version(version_output: &str, body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    fake_codex_version_to_stream(version_output, body, false)
}

fn fake_codex_version_to_stream(
    version_output: &str,
    body: &str,
    stderr: bool,
) -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("fake-codex");
    let redirect = if stderr { " >&2" } else { "" };
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] || exit 19\n[ -d \"$CODEX_HOME\" ] || exit 20\n[ \"$CODEX_HOME\" != /dev/null ] || exit 24\n[ \"$CODEX_HOME\" != \"$HOME\" ] || exit 25\n[ \"$(stat -c %a \"$CODEX_HOME\")\" = 700 ] || exit 26\n[ ! -e \"$CODEX_HOME/config.toml\" ] || exit 27\n[ ! -e \"$CODEX_HOME/auth.json\" ] || exit 28\n[ -d \"$TMPDIR\" ] || exit 29\n[ \"$TMPDIR\" != /dev/shm ] || exit 30\n[ \"$TMPDIR\" != \"$CODEX_HOME\" ] || exit 31\n[ \"$(stat -c %a \"$TMPDIR\")\" = 700 ] || exit 32\n[ \"$HOME\" = /nonexistent ] || exit 21\n[ \"$PWD\" = / ] || exit 23\n[ -z \"${{OPENAI_API_KEY+x}}\" ] || exit 22\n{body}\nprintf '%s\\n' '{}'{}\n",
        version_output.replace('\'', "'\\''"),
        redirect,
    );
    std::fs::write(&executable, script).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, executable)
}

#[test]
fn measured_codex_version_enables_both_process_config_and_relay_policy() {
    let (dir, codex) = fake_codex_version("codex-cli 0.157.0", "true");
    let supported = mcp::codex_mcp_supported_with_home_parent(
        codex.to_str().unwrap(),
        Duration::from_millis(500),
        dir.path(),
    );

    assert!(supported);
    assert!(mcp::harness_mcp_enabled(
        proto::harness::Harness::Codex,
        supported
    ));
    assert!(!mcp::codex_process_config_args(Path::new("/resident"), supported).is_empty());
    assert!(!mcp::harness_mcp_enabled(
        proto::harness::Harness::ClaudeCode,
        mcp::claude_mcp_supported(codex.to_str().unwrap())
    ));
}

#[test]
fn any_codex_version_that_names_itself_first_is_admitted() {
    for output in [
        "codex-cli 0.157.0",
        "codex-cli 0.162.1",
        "codex-cli 1.0.0-alpha.3",
        "codex-cli 9.0.0\nWARNING: a later line of stderr noise\nand another",
    ] {
        let (dir, codex) = fake_codex_version(output, "true");
        assert!(
            mcp::codex_mcp_supported_with_home_parent(
                codex.to_str().unwrap(),
                Duration::from_millis(500),
                dir.path(),
            ),
            "refused version output {output:?}"
        );
    }
}

#[test]
fn a_named_codex_first_line_is_admitted_however_much_noise_follows_it() {
    // Version detection must tolerate long warnings after the version line because stderr
    // shares the probe output.
    for noise in [300, 70_000] {
        let output = format!("codex-cli 0.162.1\n{}", "W".repeat(noise));
        let (dir, codex) = fake_codex_version(&output, "true");
        assert!(
            mcp::codex_mcp_supported_with_home_parent(
                codex.to_str().unwrap(),
                Duration::from_millis(2000),
                dir.path(),
            ),
            "refused a named first line followed by {noise} bytes of noise"
        );
    }
    let (dir, codex) = fake_codex_version(&format!("codex-cli {}", "9".repeat(300)), "true");
    assert!(!mcp::codex_mcp_supported_with_home_parent(
        codex.to_str().unwrap(),
        Duration::from_millis(2000),
        dir.path(),
    ));
}

#[test]
fn codex_version_probe_accepts_the_measured_version_on_stderr_too() {
    let (dir, codex) = fake_codex_version_to_stream("codex-cli 0.157.0", "true", true);
    assert!(mcp::codex_mcp_supported_with_home_parent(
        codex.to_str().unwrap(),
        Duration::from_millis(500),
        dir.path(),
    ));
}

#[test]
fn binaries_whose_first_line_does_not_name_codex_disable_config_and_relay() {
    for output in [
        "codex-cli 0.157.0 extra",
        "WARNING: aliases unavailable\ncodex-cli 0.157.0",
        "codex 0.157.0",
        "unrecognized 0.157.0",
        "codex-cli",
        "",
        // A truthful Claude version response must not enable Codex tools.
        "2.1.296 (Claude Code)",
    ] {
        let (dir, codex) = fake_codex_version(output, "true");
        let supported = mcp::codex_mcp_supported_with_home_parent(
            codex.to_str().unwrap(),
            Duration::from_millis(500),
            dir.path(),
        );
        assert!(
            !supported,
            "unexpectedly accepted version output {output:?}"
        );
        assert!(!mcp::harness_mcp_enabled(
            proto::harness::Harness::Codex,
            supported
        ));
        assert!(mcp::codex_process_config_args(Path::new("/resident"), supported).is_empty());
    }
}

#[test]
fn warning_and_supported_version_output_is_rejected() {
    let (dir, codex) = fake_codex_version(
        "WARNING: proceeding, even though we could not create PATH aliases: CODEX_HOME points to \"/dev/null\", but that path is not a directory\ncodex-cli 0.157.0",
        "true",
    );
    assert!(!mcp::codex_mcp_supported_with_home_parent(
        codex.to_str().unwrap(),
        Duration::from_millis(500),
        dir.path(),
    ));
}

#[test]
fn codex_version_probe_is_bounded_and_rejects_oversized_output() {
    let (dir, hanging) = fake_codex_version("unused", "while :; do :; done");
    let began = Instant::now();
    assert!(!mcp::codex_mcp_supported_with_home_parent(
        hanging.to_str().unwrap(),
        Duration::from_millis(100),
        dir.path(),
    ));
    assert!(began.elapsed() < Duration::from_secs(2));

    let (dir, too_large) = fake_codex_version(&"x".repeat(1024), "true");
    assert!(!mcp::codex_mcp_supported_with_home_parent(
        too_large.to_str().unwrap(),
        Duration::from_millis(500),
        dir.path(),
    ));
}

#[test]
fn relay_request_accepts_a_complete_delimited_line_at_the_byte_limit() {
    let (_dir, socket) = socket_path("request-at-limit");
    let peer = start_reply_peer(&socket, 128);
    let request_id = "request-at-limit";
    let request = request_with_line_len(LINE_LIMIT, request_id);

    assert!(matches!(
        mcp::relay_call_with_id(&socket, request_id, request),
        Ok(McpResponse::Unsupported { .. })
    ));
    assert_eq!(peer.join().unwrap(), Some(LINE_LIMIT));
}

#[test]
fn relay_request_refuses_a_complete_line_one_byte_over_the_limit() {
    let (_dir, socket) = socket_path("request-over-limit");
    let peer = start_reply_peer(&socket, 128);
    let request_id = "request-over-limit";
    let request = request_with_line_len(LINE_LIMIT + 1, request_id);

    let result = mcp::relay_call_with_id(&socket, request_id, request);
    assert!(result.is_err(), "oversized request was relayed: {result:?}");
    assert_eq!(
        peer.join().unwrap(),
        None,
        "oversized request reached the socket"
    );
}

fn start_custom_reply_peer(socket: &Path, response_line_len: usize) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket).unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let request: RelayRequest = serde_json::from_str(&request_line).unwrap();
        let reply = RelayReply {
            request_id: request.request_id.clone(),
            response: McpResponse::Unsupported {
                detail: "x".repeat(response_detail_len(&request.request_id, response_line_len)),
            },
        };
        let mut encoded = serde_json::to_vec(&reply).unwrap();
        encoded.push(b'\n');
        assert_eq!(encoded.len(), response_line_len);
        let mut writer = stream;
        writer.write_all(&encoded).unwrap();
    })
}

#[test]
fn relay_response_accepts_a_complete_delimited_line_at_the_byte_limit() {
    let (_dir, socket) = socket_path("response-at-limit");
    let peer = start_custom_reply_peer(&socket, LINE_LIMIT);

    assert!(matches!(
        mcp::relay_call(&socket, McpRequest::ListResidents),
        Ok(McpResponse::Unsupported { .. })
    ));
    peer.join().unwrap();
}

#[test]
fn relay_response_refuses_a_complete_line_one_byte_over_the_limit() {
    let (_dir, socket) = socket_path("response-over-limit");
    let peer = start_custom_reply_peer(&socket, LINE_LIMIT + 1);

    let result = mcp::relay_call(&socket, McpRequest::ListResidents);
    assert!(
        result.is_err(),
        "oversized response was accepted: {result:?}"
    );
    peer.join().unwrap();
}

#[test]
fn relay_response_requires_the_newline_delimiter_even_for_complete_json() {
    let (_dir, socket) = socket_path("truncated-response");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let request: RelayRequest = serde_json::from_str(&request_line).unwrap();
        serde_json::to_writer(
            stream,
            &RelayReply {
                request_id: request.request_id,
                response: McpResponse::Unsupported {
                    detail: "ok".into(),
                },
            },
        )
        .unwrap();
    });

    let result = mcp::relay_call(&socket, McpRequest::ListResidents);
    assert!(
        result.is_err(),
        "unterminated relay frame was accepted: {result:?}"
    );
    peer.join().unwrap();
}

#[test]
fn relay_replies_pending_without_waiting_for_a_long_operation_to_finish() {
    let (dir, socket) = socket_path("pending-reply");
    let operation_file = dir.path().join("durable-operation.json");
    let peer_operation_file = operation_file.clone();
    let listener = UnixListener::bind(&socket).unwrap();
    let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let request: RelayRequest = serde_json::from_str(&request_line).unwrap();
        std::fs::write(
            &peer_operation_file,
            br#"{"operation_id":"operation-17","state":"queued"}"#,
        )
        .unwrap();
        let mut writer = stream;
        serde_json::to_writer(
            &mut writer,
            &RelayReply {
                request_id: request.request_id,
                response: McpResponse::Pending {
                    operation_id: "operation-17".into(),
                },
            },
        )
        .unwrap();
        writer.write_all(b"\n").unwrap();
        // Keep the durable operation queued until the relay caller receives its pending id.
        finish_rx.recv().unwrap();
    });

    let began = Instant::now();
    let response = mcp::relay_call(
        &socket,
        McpRequest::LaunchResident {
            name: "child".into(),
            harness: proto::harness::Harness::Codex,
            dir: "/srv/p".into(),
            prompt: "long work".into(),
        },
    )
    .unwrap();
    assert_eq!(
        response,
        McpResponse::Pending {
            operation_id: "operation-17".into()
        }
    );
    assert!(began.elapsed() < mcp::RELAY_TIMEOUT);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(operation_file).unwrap())
            .unwrap(),
        json!({"operation_id":"operation-17","state":"queued"})
    );
    finish_tx.send(()).unwrap();
    peer.join().unwrap();
}

#[test]
fn relay_operation_status_is_scoped_to_the_authenticated_owner() {
    struct MockDurableOperations;

    impl mcp::DurableOperationLookup for MockDurableOperations {
        fn get(&self, operation_id: &str) -> Option<(String, serde_json::Value)> {
            (operation_id == "operation-17")
                .then(|| ("resident-owner-a".into(), json!({"state":"queued"})))
        }
    }

    let store = MockDurableOperations;
    assert_eq!(
        mcp::operation_status_for_owner(&store, "resident-owner-a", "operation-17"),
        Some(McpResponse::OperationStatus {
            operation_id: "operation-17".into(),
            state: json!({"state":"queued"}),
        })
    );
    assert_eq!(
        mcp::operation_status_for_owner(&store, "resident-owner-b", "operation-17"),
        None,
        "a different authenticated owner learned another resident's operation"
    );
    assert_eq!(
        mcp::operation_status_for_owner(&store, "resident-owner-a", "missing"),
        None
    );
}

#[test]
fn claude_additive_configuration_is_non_strict_and_stays_compatibility_blocked() {
    let config_args = mcp::claude_process_config_args(Path::new("/usr/local/bin/tunel-resident"));
    assert_eq!(config_args[0], "--mcp-config");
    assert_eq!(config_args.len(), 2);
    let config: serde_json::Value = serde_json::from_str(&config_args[1]).unwrap();
    assert_eq!(
        config["mcpServers"]["tunel"]["command"],
        "/usr/local/bin/tunel-resident"
    );
    assert_eq!(
        config["mcpServers"]["tunel"]["args"],
        json!(["--mcp-bridge"])
    );
    assert_eq!(
        config["mcpServers"]["tunel"]["env"]["TUNEL_MCP_RELAY_SOCKET"],
        "/tmp/tunel-mcp-relay.sock"
    );
    assert!(!config_args
        .iter()
        .any(|arg| arg.contains("strict-mcp-config")));
    assert!(
        !mcp::harness_mcp_enabled(proto::harness::Harness::ClaudeCode, false),
        "unverified Claude versions must remain blocked"
    );
}

#[test]
fn codex_layering_preserves_seeded_global_config_and_auth_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let auth_path = dir.path().join("auth.json");
    let config =
        b"[mcp_servers.baseline]\ncommand = \"baseline\"\n\n[analytics]\nenabled = false\n";
    let auth = b"{\"sentinel\":\"unchanged\"}\n";
    std::fs::write(&config_path, config).unwrap();
    std::fs::write(&auth_path, auth).unwrap();

    let args = mcp::codex_process_config_args(Path::new("/usr/local/bin/tunel-resident"), true);
    assert_eq!(
        args,
        [
            "-c",
            "mcp_servers.tunel.command=\"/usr/local/bin/tunel-resident\"",
            "-c",
            "mcp_servers.tunel.args=[\"--mcp-bridge\"]",
            "-c",
            "mcp_servers.tunel.env.TUNEL_MCP_RELAY_SOCKET=\"/tmp/tunel-mcp-relay.sock\"",
        ]
        .map(str::to_owned)
    );
    assert!(mcp::harness_mcp_enabled(
        proto::harness::Harness::Codex,
        true
    ));
    assert_eq!(std::fs::read(&config_path).unwrap(), config);
    assert_eq!(std::fs::read(&auth_path).unwrap(), auth);
}

#[test]
fn unverified_claude_mcp_neither_advertises_a_server_nor_binds_the_relay() {
    assert!(!mcp::harness_mcp_enabled(
        proto::harness::Harness::ClaudeCode,
        false
    ));
    assert!(!mcp::harness_mcp_enabled(
        proto::harness::Harness::Codex,
        false
    ));
}

#[test]
fn claude_correlated_echo_acceptance_requires_an_allowlisted_exact_version() {
    assert!(!mcp::claude_correlated_echo_acceptance_enabled(None));
    assert!(mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.312"
    )));
    assert!(!mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.283"
    )));
    assert!(!mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.283-nightly"
    )));
    assert!(!mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.312-nightly"
    )));
    assert!(mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.332"
    )));
    assert!(!mcp::claude_correlated_echo_acceptance_enabled(Some(
        "2.1.331"
    )));
}

#[test]
fn synthetic_claude_echo_acceptance_is_debug_only_and_exact_fixture_scoped() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../pwa/test/walkthrough/fixtures/fake-harness.sh");
    let other = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../pwa/test/walkthrough/fixtures/fake-codex-launcher.mjs");

    assert!(!mcp::synthetic_claude_correlated_echo_acceptance_enabled(
        &fixture, None, true,
    ));
    assert!(!mcp::synthetic_claude_correlated_echo_acceptance_enabled(
        &other,
        Some(&fixture),
        true,
    ));
    assert!(!mcp::synthetic_claude_correlated_echo_acceptance_enabled(
        &fixture,
        Some(&fixture),
        false,
    ));
    assert_eq!(
        mcp::synthetic_claude_correlated_echo_acceptance_enabled(&fixture, Some(&fixture), true,),
        cfg!(debug_assertions),
    );
}

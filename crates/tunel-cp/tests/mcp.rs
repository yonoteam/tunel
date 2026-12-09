use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
    thread,
};
use tunel_cp::{
    adapter::{CpToShim, McpRequest, McpResponse, ShimToCp},
    mcp,
};

fn test_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn stress_fixtures_answer_the_claude_capability_probe_without_running_workloads() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    for fixture in ["forkbomb-resident.sh", "greedy-resident.sh"] {
        let output = Command::new("timeout")
            .args(["--signal=TERM", "--kill-after=1s", "2s"])
            .arg(format!("{fixtures}{fixture}"))
            .args([
                "--permission-prompt-tool",
                "stdio",
                "--print",
                "--output-format",
                "stream-json",
            ])
            .output()
            .expect("GNU timeout and fixture should be runnable");
        assert_eq!(
            output.status.code(),
            Some(1),
            "{fixture} did not exit promptly as a capability probe: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--verbose"),
            "{fixture} did not return the expected probe diagnostic: {output:?}"
        );
        assert!(
            output.stdout.is_empty(),
            "{fixture} emitted a workload record during capability probing"
        );
    }
}

#[test]
fn the_resident_tool_surface_includes_owner_scoped_operation_status() {
    let names = mcp::tool_definitions()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "list_residents",
            "send_message",
            "reply_message",
            "request_access",
            "operation_status",
            "app_guide"
        ]
    );
    assert!(
        mcp::tool_definitions_for(true, true, true)
            .iter()
            .any(|tool| tool["name"] == "launch_resident"),
        "an explicitly enabled compatibility gate preserves the launch tool"
    );
}

#[test]
fn operation_status_decodes_only_the_operation_id_not_an_owner_claim() {
    let request = serde_json::from_value::<McpRequest>(json!({
        "operation_status":{"operation_id":"operation-17"}
    }));
    assert!(
        request.is_ok(),
        "operation_status was not accepted: {request:?}"
    );
    assert!(mcp::decode_tool_call(
        "operation_status",
        json!({"operation_id":"operation-17","owner_id":"other-resident"})
    )
    .is_err());
}

#[test]
fn tool_arguments_decode_to_the_closed_request_vocabulary() {
    assert_eq!(
        mcp::decode_tool_call("list_residents", json!({})).unwrap(),
        McpRequest::ListResidents
    );
    assert_eq!(
        mcp::decode_tool_call("list_residents", json!({"after":"cursor-1"})).unwrap(),
        McpRequest::ListResidentsAfter {
            after: "cursor-1".into()
        }
    );
    assert_eq!(
        mcp::decode_tool_call("send_message", json!({"to":"resident-a","text":"hello"})).unwrap(),
        McpRequest::SendMessage {
            to: "resident-a".into(),
            text: "hello".into()
        }
    );
    assert_eq!(
        mcp::decode_tool_call("reply_message", json!({"exchange_id":"x-1","text":"yes"})).unwrap(),
        McpRequest::ReplyMessage {
            exchange_id: "x-1".into(),
            text: "yes".into()
        }
    );
    assert_eq!(
        mcp::decode_tool_call(
            "launch_resident",
            json!({"name":"worker","harness":"codex","dir":"/work","prompt":"go"})
        )
        .unwrap(),
        McpRequest::LaunchResident {
            name: "worker".into(),
            harness: proto::harness::Harness::Codex,
            dir: "/work".into(),
            prompt: "go".into(),
        }
    );
    assert_eq!(
        mcp::decode_tool_call(
            "request_access",
            json!({"path":"../shared","reason":"run integration tests"})
        )
        .unwrap(),
        McpRequest::RequestAccess {
            path: "../shared".into(),
            reason: "run integration tests".into()
        }
    );
}

#[test]
fn unknown_tools_and_malformed_or_extra_arguments_are_refused() {
    for (name, args) in [
        ("delete_resident", json!({})),
        ("send_message", json!({"to":"resident-a"})),
        ("list_residents", json!({"model_id":"caller"})),
        ("list_residents", json!({"after":7})),
        (
            "list_residents",
            json!({"after":"cursor-1","model_id":"caller"}),
        ),
        (
            "launch_resident",
            json!({"name":"x","harness":"other","dir":"/","prompt":""}),
        ),
    ] {
        assert!(mcp::decode_tool_call(name, args).is_err(), "{name}");
    }
}

#[test]
fn request_body_has_no_caller_identity_and_cannot_encode_other_adapter_verbs() {
    let request = McpRequest::SendMessage {
        to: "other".into(),
        text: "hi".into(),
    };
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire, json!({"send_message":{"to":"other","text":"hi"}}));
    assert!(serde_json::from_value::<McpRequest>(json!({"hello":{"model_id":"forged"}})).is_err());
    assert!(serde_json::from_value::<McpRequest>(
        json!({"trace":{"model_id":"forged","record":{}}})
    )
    .is_err());
    assert!(serde_json::from_value::<McpRequest>(
        json!({"approval_requested":{"model_id":"forged"}})
    )
    .is_err());
    assert!(serde_json::from_value::<McpRequest>(
        json!({"send_message":{"to":"x","text":"hi","caller_id":"forged"}})
    )
    .is_err());
}

#[test]
fn authenticated_adapter_envelope_owns_resident_identity_and_message_correlation() {
    let inbound = ShimToCp::McpRequest {
        model_id: "resident-a".into(),
        request_id: "bridge-4".into(),
        request: McpRequest::ListResidents,
    };
    assert_eq!(inbound.model_id(), "resident-a");
    let encoded = serde_json::to_value(&inbound).unwrap();
    assert_eq!(encoded["model_id"], "resident-a");
    assert!(encoded["request"].get("model_id").is_none());

    let outbound = CpToShim::McpResponse {
        request_id: "bridge-4".into(),
        response: McpResponse::Unsupported {
            detail: "not implemented yet".into(),
        },
    };
    assert_eq!(
        serde_json::from_value::<CpToShim>(serde_json::to_value(&outbound).unwrap()).unwrap(),
        outbound
    );
}

#[test]
fn an_mcp_response_must_match_the_waiter_request_id() {
    let matching = CpToShim::McpResponse {
        request_id: "bridge-4".into(),
        response: McpResponse::Unsupported {
            detail: "unsupported".into(),
        },
    };
    let mismatched = CpToShim::McpResponse {
        request_id: "bridge-5".into(),
        response: McpResponse::Unsupported {
            detail: "unsupported".into(),
        },
    };
    assert!(mcp::response_matches("bridge-4", &matching));
    assert!(!mcp::response_matches("bridge-4", &mismatched));
}

#[test]
fn tools_list_requires_the_authenticated_shim_relay() {
    let initialize = mcp::handle_json_rpc(&json!({
        "jsonrpc":"2.0", "id":1, "method":"initialize", "params":{}
    }));
    assert_eq!(initialize.as_ref().unwrap()["id"], 1);
    assert!(
        mcp::handle_json_rpc(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .is_none()
    );
    let tools =
        mcp::handle_json_rpc(&json!({"jsonrpc":"2.0","id":"l","method":"tools/list","params":{}}))
            .unwrap();
    assert_eq!(tools["id"], "l");
    assert!(tools["error"].is_object());
    assert!(
        mcp::handle_json_rpc(&json!({"jsonrpc":"2.0","id":2,"method":"resources/list"})).unwrap()
            ["error"]
            .is_object()
    );
}

#[test]
fn initialize_negotiates_only_the_captured_supported_protocol_versions() {
    for (requested, negotiated) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2099-01-01", "2025-11-25"),
    ] {
        let response = mcp::handle_json_rpc(&json!({
            "jsonrpc":"2.0",
            "id":"initialize",
            "method":"initialize",
            "params":{"protocolVersion":requested}
        }))
        .unwrap();
        assert_eq!(
            response["result"]["protocolVersion"], negotiated,
            "requested {requested}"
        );
    }
}

#[test]
fn response_id_mismatch_is_explicitly_rejected() {
    let result = mcp::validate_json_rpc_response(
        "relay-1",
        &json!({"jsonrpc":"2.0","id":"relay-2","result":{}}),
    );
    assert!(result.is_err());
}

#[test]
fn bridge_subcommand_is_available_on_the_installed_shim_artifact() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .args(["--mcp-bridge", "--help"])
        .output()
        .expect("run bridge help");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn stdio_bridge_runs_the_mcp_handshake_and_correlates_a_relayed_tool_call() {
    let dir = test_dir();
    let socket = dir.path().join("relay.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = thread::spawn(move || {
        for request in [McpRequest::ListTools, McpRequest::ListResidents] {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let relay: mcp::RelayRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(relay.request, request);
            assert!(!line.contains("model_id"), "{line}");
            let response = match request {
                McpRequest::ListTools => McpResponse::ToolDefinitions {
                    tools: mcp::tool_definitions(),
                },
                _ => McpResponse::Unsupported {
                    detail: "temporary stub".into(),
                },
            };
            let reply = mcp::RelayReply {
                request_id: relay.request_id,
                response,
            };
            serde_json::to_writer(&mut writer, &reply).unwrap();
            writer.write_all(b"\n").unwrap();
        }
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .arg("--mcp-bridge")
        .env(mcp::RELAY_SOCKET_ENV, &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let mut output = BufReader::new(output);
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["id"],
        1
    );
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":"list","method":"tools/list","params":{}})
    )
    .unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let tools = serde_json::from_str::<serde_json::Value>(&line).unwrap();
    assert_eq!(tools["id"], "list");
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    assert!(
        tools.iter().all(|tool| tool["name"] != "launch_resident"),
        "the default production MCP surface must not advertise automatic resident launch"
    );
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":"call-7","method":"tools/call","params":{"name":"list_residents","arguments":{}}})).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let result = serde_json::from_str::<serde_json::Value>(&line).unwrap();
    assert_eq!(result["id"], "call-7");
    assert_eq!(
        result["result"],
        json!({
            "content":[{"type":"text","text":"temporary stub"}],
            "isError":true
        })
    );
    assert!(result.get("error").is_none());
    drop(input);
    assert!(child.wait().unwrap().success());
    peer.join().unwrap();
}

#[test]
fn bridge_cannot_speak_directly_to_the_authenticated_adapter_socket() {
    let dir = test_dir();
    let socket = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(
            serde_json::from_str::<ShimToCp>(&line).is_err(),
            "the bridge unexpectedly spoke the authenticated adapter vocabulary: {line}"
        );
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .arg("--mcp-bridge")
        .env(mcp::RELAY_SOCKET_ENV, &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_residents","arguments":{}}})).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["error"]["code"],
        -32002
    );
    drop(input);
    assert!(child.wait().unwrap().success());
    peer.join().unwrap();
}

#[test]
fn relay_refuses_a_response_with_the_wrong_correlation_id() {
    let dir = test_dir();
    let socket = dir.path().join("relay.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut writer = stream;
        serde_json::to_writer(
            &mut writer,
            &mcp::RelayReply {
                request_id: "wrong-id".into(),
                response: McpResponse::Unsupported {
                    detail: "wrong".into(),
                },
            },
        )
        .unwrap();
        writer.write_all(b"\n").unwrap();
    });
    let error = mcp::relay_call(&socket, McpRequest::ListResidents).unwrap_err();
    assert!(
        error.to_string().contains("correlation mismatch"),
        "{error}"
    );
    peer.join().unwrap();
}

fn app_guide_definition_everywhere() -> Vec<bool> {
    [
        (true, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ]
    .into_iter()
    .map(|(initiate, reply, launch)| {
        mcp::tool_definitions_for(initiate, reply, launch)
            .iter()
            .any(|tool| tool["name"] == "app_guide")
    })
    .collect()
}

#[test]
fn every_resident_is_offered_app_guide() {
    assert_eq!(app_guide_definition_everywhere(), [true; 4]);
    let tool = mcp::tool_definitions()
        .into_iter()
        .find(|tool| tool["name"] == "app_guide")
        .unwrap();
    assert_eq!(
        tool["description"],
        "How to build a web app the operator can open from the tunel phone app. Read it before building one."
    );
    assert_eq!(
        tool["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );
}

/// Observe relay connections while asking the bridge for the locally answered app guide.
fn call_app_guide(arguments: serde_json::Value) -> (serde_json::Value, bool) {
    let dir = test_dir();
    let socket = dir.path().join("relay.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .arg("--mcp-bridge")
        .env(mcp::RELAY_SOCKET_ENV, &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":"guide","method":"tools/call",
            "params":{"name":"app_guide","arguments":arguments}})
    )
    .unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    drop(input);
    child.wait().unwrap();
    let reached = listener.accept().is_ok();
    (serde_json::from_str(&line).unwrap(), reached)
}

#[test]
fn app_guide_returns_the_guide() {
    let (answer, _) = call_app_guide(json!({}));
    assert_eq!(answer["id"], "guide");
    assert!(answer["result"].get("isError").is_none(), "{answer}");
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    for needle in [
        "tunel-app.toml",
        "127.0.0.1:$PORT",
        "TUNEL_APP_ORIGIN",
        "SIGTERM",
        "0.0.0.0",
        "localStorage",
        "can be lost when tunel reclaims an address for a page folder",
        "at most 3 redirects",
        "writes",
        "apps.json",
    ] {
        assert!(text.contains(needle), "the guide lacks {needle:?}");
    }
    // Keep a trailing slash on a direct child folder example. Without slash or extension,
    // `pathLinkTarget` treats a bare name as text instead of a tappable path.
    assert!(
        text.contains("for example `` `yearly/` `` or `` `apps/yearly` ``"),
        "the guide's reply example is not the tappable `yearly/` form"
    );
    assert!(
        !text.contains("`yearly` "),
        "the guide still shows a bare `yearly` as a reply example"
    );
    for refusal in proto::app::AppRefusal::ALL {
        let Some(sentence) = refusal_sentence(refusal) else {
            continue;
        };
        assert!(
            text.contains(sentence),
            "the guide lacks the sentence the phone shows for {}: {sentence:?}",
            refusal.as_wire()
        );
    }
}

/// The helper matches phone refusal sentences from `APP_REFUSAL_SENTENCE` in pwa/src/model/refusals.ts. Use
/// an exhaustive match so new variants require an explicit guide expectation.
fn refusal_sentence(refusal: proto::app::AppRefusal) -> Option<&'static str> {
    use proto::app::AppRefusal::*;
    Some(match refusal {
        NotAnApp => "This folder is not an app.",
        BadManifest => "The app’s settings file has a mistake.",
        StartFailed => "The app’s command could not be started.",
        ResourceSafetyUnavailable => "Safety limits could not be set up. No app was started.",
        DiskEmergency => "The disk is almost full. No app was started. Free space, then try again.",
        DiskSafetyUnavailable => "The disk could not be checked. No app was started. Try again.",
        Exited => "Stopped while starting.",
        NotReady => "The app started but did not answer in time.",
        EntryFailed => "Its first page did not load.",
        ListensBeyondLoopback => "The app was reachable from your network, so it was stopped.",
        RefusesFraming => "This app can’t be shown here.",
        PortUnavailable => "The app’s address is in use by something else.",
        NoFreePort => "Too many apps have been opened, and no address is free.",
        Superseded => return None,
    })
}

#[test]
fn app_guide_shows_one_table_per_example() {
    let (answer, _) = call_app_guide(json!({}));
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    // Parse complete fenced TOML examples because residents can copy each as a manifest.
    let blocks: Vec<&str> = text
        .split("```toml\n")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap())
        .collect();
    let has = |block: &str, table: &str| block.lines().any(|l| l.trim_start().starts_with(table));
    let statics = blocks
        .iter()
        .filter(|b| has(b, "[static]") && !has(b, "[serve]"))
        .count();
    let served = blocks
        .iter()
        .filter(|b| has(b, "[serve]") && !has(b, "[static]"))
        .count();
    assert_eq!(
        (blocks.len(), statics, served),
        (2, 1, 1),
        "the guide's examples are not one static app and one served app: {blocks:#?}"
    );
}

#[test]
fn app_guide_refuses_arguments() {
    let (answer, _) = call_app_guide(json!({"topic":"static"}));
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert!(answer.get("result").is_none(), "{answer}");
}

#[test]
fn app_guide_never_reaches_the_control_plane() {
    let (answer, reached) = call_app_guide(json!({}));
    assert!(answer.get("error").is_none(), "{answer}");
    assert!(!reached, "app_guide opened a relay connection");
}

//! What the real harnesses send to tunel's MCP bridge, replayed through it.
//!
//! The lines are the captures themselves, recorded, with paths and account
//! details replaced, into
//! `tests/fixtures/mcp-envelopes/` (its README names where they came from).
//! Every `tools/call` and every `tools/list` in those
//! captures is pushed through the real `tunel-resident --mcp-bridge` against a
//! fake relay socket, and the test asserts what reaches the relay — the same
//! place a coordinator's message would leave the bridge in production.
//!
//! The second half covers the harness probe that decides whether a resident
//! gets the tunel tools at all, exercised through the shim's own launch path
//! (inside the unit) rather than only through the daemon's call.

use proto::testing::{try_wait, wait_past, PROCESS_START};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use tunel_cp::adapter::{McpRequest, McpResponse};
use tunel_cp::mcp::{self, RelayReply, RelayRequest};

fn line_envelope(harness: &str, mode: &str, history: bool) -> (Vec<Value>, Vec<Value>) {
    use proto::testing::{try_wait_past, WAIT};
    use std::time::Duration;
    const ENVELOPE_DEADLINE: Duration = Duration::from_secs(10);
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tunel-resident"));
    command
        .args([
            "--model-id",
            "envelope",
            "--harness",
            harness,
            "--harness-bin",
        ])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/line-envelope.mjs"
        ))
        .arg("--socket")
        .arg(&socket)
        .arg("--dir")
        .arg(dir.path())
        .env("ENVELOPE_MODE", mode)
        .env_remove(mcp::RELAY_SOCKET_ENV)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if history {
        command.args(["--resume", "fixture"]);
    }
    if mode == "blocked-input" || mode == "failed-input-stream" {
        command.arg("--prompt").arg("p".repeat(64 * 1024));
    }
    let mut shim = command.spawn().unwrap();
    let shim_group = unsafe { libc::getpgid(shim.id() as i32) };
    let (tx, rx) = std::sync::mpsc::channel();
    let receiver = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        for line in BufReader::new(stream).lines() {
            let line = line.unwrap();
            if tx
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let mut messages = Vec::new();
    let outcome = try_wait_past(
        ENVELOPE_DEADLINE + WAIT,
        "bounded harness to exit and flush",
        || {
            messages.extend(rx.try_iter());
            Ok(shim.try_wait().map_err(|e| e.to_string())?.map(drop))
        },
    );
    // Independent cleanup applies to RED too, and cannot target the test group.
    let pids: Vec<i32> = std::fs::read_to_string(dir.path().join("pids"))
        .unwrap_or_default()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    let alive: Vec<_> = pids
        .iter()
        .copied()
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
                s.split_once(") ")
                    .is_some_and(|(_, tail)| !tail.starts_with('Z'))
            })
        })
        .collect();
    for pid in &pids {
        unsafe {
            libc::kill(*pid, libc::SIGKILL);
        }
    }
    let _ = shim.kill();
    let _ = shim.wait();
    // A failed startup can precede the adapter connection. Release accept in
    // that RED case as well; the empty connection immediately reaches EOF.
    let _ = std::os::unix::net::UnixStream::connect(&socket);
    receiver.join().unwrap();
    messages.extend(rx.try_iter());
    assert!(outcome.is_ok(), "{harness}/{mode}: {outcome:?}");
    assert!(
        alive.is_empty(),
        "harness group left live processes: {alive:?}"
    );
    let groups: Vec<i32> = std::fs::read_to_string(dir.path().join("groups"))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(
        groups,
        vec![pids[0], pids[0]],
        "harness and descendant must share their own group"
    );
    assert_ne!(
        shim_group, pids[0],
        "shim must remain outside the killed group"
    );
    let requests = std::fs::read_to_string(dir.path().join("requests"))
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    (messages, requests)
}

#[test]
fn oversized_claude_and_codex_lines_stop_the_whole_group_and_explain_once() {
    for harness in ["claude-code", "codex"] {
        for mode in ["ordinary", "invalid"] {
            let (messages, _) = line_envelope(harness, mode, false);
            let expected = if mode == "invalid" {
                "harness_invalid_text"
            } else {
                "harness_line_too_large"
            };
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["record"]["subtype"] == expected)
                    .count(),
                1,
                "{harness}/{mode}"
            );
            let detail = if mode == "invalid" {
                "The resident stopped because its harness emitted invalid UTF-8 text."
            } else {
                "The resident stopped because its harness emitted a line larger than 16 MiB."
            };
            assert!(messages.iter().any(|m| m["record"]["detail"] == detail));
            assert!(!messages.iter().any(|m| m["record"]["type"] == "unparsed"));
        }
    }
}

#[test]
fn blocked_stdin_and_several_complete_lines_cannot_hide_an_overflow() {
    for harness in ["claude-code", "codex"] {
        let (messages, _) = line_envelope(harness, "blocked-input", false);
        assert_eq!(
            messages
                .iter()
                .filter(|m| {
                    m["record"]["detail"] ==
            "The resident stopped because its harness emitted a line larger than 16 MiB."
                })
                .count(),
            1,
            "{harness}"
        );
    }
}

#[test]
fn failed_input_is_terminal_even_while_both_harnesses_keep_stdout_busy() {
    for harness in ["claude-code", "codex"] {
        let (messages, _) = line_envelope(harness, "failed-input-stream", false);
        let failures: Vec<_> = messages
            .iter()
            .filter(|m| m["record"]["subtype"] == "harness_input_unavailable")
            .collect();
        assert_eq!(failures.len(), 1, "{harness}");
        assert_eq!(
            failures[0]["record"]["detail"],
            "The resident stopped because its harness stopped accepting input."
        );
    }
}

#[test]
fn both_harnesses_accept_exactly_sixteen_mib_before_the_delimiter() {
    for harness in ["claude-code", "codex"] {
        let (messages, _) = line_envelope(harness, "boundary", false);
        assert!(
            messages
                .iter()
                .any(|m| m["record"]["type"] == "boundary" || m["record"]["method"] == "boundary"),
            "{harness}"
        );
        assert!(!messages
            .iter()
            .any(|m| m["record"]["subtype"] == "harness_line_too_large"));
    }
}

#[test]
fn oversized_history_retries_same_cursor_without_skipping_or_duplication() {
    for mode in ["retry-two", "retry-one", "turns-retry"] {
        let (messages, requests) = line_envelope("codex", mode, true);
        let ids: Vec<_> = messages
            .iter()
            .filter(|m| m["op"] == "held")
            .map(|m| m["item"]["id"].clone())
            .collect();
        assert_eq!(ids, vec![json!("item-1"), json!("item-2"), json!("item-3")]);
        assert_eq!(
            messages.iter().filter(|m| m["op"] == "held_done").count(),
            1
        );
        for method in ["thread/turns/list", "thread/items/list"] {
            let pages: Vec<_> = requests.iter().filter(|r| r["method"] == method).collect();
            assert_eq!(pages[0]["params"]["limit"], 4);
            if method == "thread/items/list" || mode == "turns-retry" {
                assert_eq!(pages[1]["params"]["limit"], 2);
                assert_eq!(pages[1]["params"]["cursor"], pages[0]["params"]["cursor"]);
                if mode == "retry-one" || method == "thread/turns/list" {
                    assert_eq!(pages[2]["params"]["limit"], 1);
                    assert_eq!(pages[2]["params"]["cursor"], pages[0]["params"]["cursor"]);
                }
            }
        }
    }
}

fn unfinishable_history_stops(mode: &str) {
    let (messages, _) = line_envelope("codex", mode, true);
    let expected = if mode == "history-invalid" {
        "harness_invalid_text"
    } else {
        "harness_line_too_large"
    };
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["record"]["subtype"] == expected)
            .count(),
        1,
        "{mode}"
    );
    assert_eq!(
        messages.iter().filter(|m| m["op"] == "held_done").count(),
        1,
        "{mode}"
    );
    assert!(!messages.iter().any(|m| m["op"] == "held"), "{mode}");
    let detail = match mode {
        "one-too-large" => {
            "The resident stopped because a one-item history response was larger than 16 MiB."
        }
        "drain-cap" => {
            "The resident stopped because its history response exceeded the 64 MiB drain limit."
        }
        "stall" | "unterminated" => {
            "The resident stopped because its history response did not finish within 10 seconds."
        }
        "history-eof" | "short-history-eof" => {
            "The resident stopped because its history response ended without a newline."
        }
        "history-invalid" => "The resident stopped because its harness emitted invalid UTF-8 text.",
        _ => "The resident stopped because its harness emitted a line larger than 16 MiB.",
    };
    assert!(
        messages.iter().any(|m| m["record"]["detail"] == detail),
        "{mode}"
    );
}

#[test]
fn unfinishable_history_one_too_large_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("one-too-large");
}

#[test]
fn unfinishable_history_ambiguous_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("ambiguous");
}

#[test]
fn unfinishable_history_drain_cap_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("drain-cap");
}

#[test]
fn unfinishable_history_unterminated_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("unterminated");
}

#[test]
fn unfinishable_history_stall_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("stall");
}

#[test]
fn unfinishable_history_history_eof_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("history-eof");
}

#[test]
fn unfinishable_history_short_history_eof_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("short-history-eof");
}

#[test]
fn unfinishable_history_history_invalid_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("history-invalid");
}

#[test]
fn unfinishable_history_resume_overflow_stops_with_one_explanation_and_one_held_done() {
    unfinishable_history_stops("resume-overflow");
}

fn capture_dir() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/mcp-envelopes"
    ))
}

/// Every `requests.jsonl` in the fixture directory, as `(run, lines)`. A
/// missing directory fails the test rather than skipping it: a replay that
/// silently replays nothing would read as a pass.
fn captured_runs() -> Vec<(String, Vec<Value>)> {
    let dir = capture_dir();
    let mut runs = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("capture directory {} unreadable: {err}", dir.display()))
    {
        let path = entry.unwrap().path().join("requests.jsonl");
        if !path.is_file() {
            continue;
        }
        let run = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let lines = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                // The capture stub wrapped each received line verbatim as
                // `{"line": "<what the harness wrote>"}`.
                let wrapper: Value = serde_json::from_str(line).unwrap();
                serde_json::from_str(wrapper["line"].as_str().unwrap()).unwrap()
            })
            .collect();
        runs.push((run, lines));
    }
    runs.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(
        runs.iter().any(|(run, _)| run.starts_with("claude"))
            && runs.iter().any(|(run, _)| run.starts_with("codex")),
        "the capture directory must hold runs from both harnesses: {:?}",
        runs.iter().map(|(run, _)| run).collect::<Vec<_>>()
    );
    runs
}

/// A relay that answers every connection with one reply and records what it
/// was asked, in order.
fn fake_relay(socket: &Path) -> Arc<Mutex<Vec<McpRequest>>> {
    let listener = UnixListener::bind(socket).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut line = String::new();
            if BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let relay: RelayRequest = serde_json::from_str(&line).unwrap();
            let response = match relay.request {
                McpRequest::ListTools => McpResponse::ToolDefinitions {
                    tools: mcp::tool_definitions_for(true, true, false),
                },
                _ => McpResponse::Unsupported {
                    detail: "relay stub".into(),
                },
            };
            record.lock().unwrap().push(relay.request);
            let mut writer = stream;
            serde_json::to_writer(
                &mut writer,
                &RelayReply {
                    request_id: relay.request_id,
                    response,
                },
            )
            .unwrap();
            writer.write_all(b"\n").unwrap();
        }
    });
    seen
}

/// What a captured `tools/call` must become at the relay, worked out from the
/// captured arguments by hand rather than by the bridge's own decoder.
fn expected_request(name: &str, arguments: &Value) -> McpRequest {
    let text = |key: &str| arguments[key].as_str().unwrap().to_owned();
    match name {
        "list_residents" => McpRequest::ListResidents,
        "send_message" => McpRequest::SendMessage {
            to: text("to"),
            text: text("text"),
        },
        "reply_message" => McpRequest::ReplyMessage {
            exchange_id: text("exchange_id"),
            text: text("text"),
        },
        "operation_status" => McpRequest::OperationStatus {
            operation_id: text("operation_id"),
        },
        other => panic!("the capture holds a tool this replay does not know: {other}"),
    }
}

#[test]
fn every_captured_harness_envelope_reaches_the_relay_as_the_request_it_names() {
    let mut calls = 0;
    let mut lists = 0;
    for (run, lines) in captured_runs() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("relay.sock");
        let seen = fake_relay(&socket);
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
        let mut expected = Vec::new();

        for mut message in lines {
            let method = message["method"].as_str().unwrap_or_default().to_owned();
            // Claude probes `server/discover` before `initialize` and copes
            // with the bridge's -32601; nothing about that answer is changing,
            // so it is not replayed here.
            if method == "server/discover" {
                continue;
            }
            if method == "tools/call" {
                let params = message["params"].as_object_mut().unwrap();
                if params["name"] == "reply_message" {
                    // The capture stub declared `reply_message` with an
                    // argument named `message_id`; the real tool takes
                    // `exchange_id`. The envelope is what was measured, so the
                    // argument is renamed here and its value kept.
                    let arguments = params["arguments"].as_object_mut().unwrap();
                    if let Some(value) = arguments.remove("message_id") {
                        arguments.insert("exchange_id".into(), value);
                    }
                }
                expected.push(expected_request(
                    params["name"].as_str().unwrap(),
                    &params["arguments"],
                ));
                calls += 1;
            }
            if method == "tools/list" {
                expected.push(McpRequest::ListTools);
                lists += 1;
            }
            writeln!(input, "{message}").unwrap();
            if message.get("id").is_none() {
                continue;
            }
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let answer: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(answer["id"], message["id"], "{run}: {line}");
            assert!(
                answer.get("error").is_none(),
                "{run}: the bridge refused a captured {method}: {line}"
            );
        }
        drop(input);
        assert!(
            child.wait().unwrap().success(),
            "{run}: bridge exited badly"
        );
        assert_eq!(*seen.lock().unwrap(), expected, "{run}");
    }
    assert!(
        calls > 0 && lists > 0,
        "replayed {calls} calls, {lists} lists"
    );
}

/// The capture is only worth replaying if it still carries what made the
/// bridge refuse it: `_meta` on Codex's `tools/list` and on every `tools/call`.
#[test]
fn the_captures_still_carry_the_meta_the_bridge_once_refused() {
    let runs = captured_runs();
    for (run, lines) in &runs {
        for message in lines {
            if message["method"] == "tools/call" {
                assert!(message["params"]["_meta"].is_object(), "{run}: {message}");
            }
            if message["method"] == "tools/list" && run.starts_with("codex") {
                assert_eq!(message["params"], json!({"_meta":{"progressToken":0}}));
            }
        }
    }
}

/// Runs the shim (not the bridge) against a fake Claude whose `--version`
/// prints `version_output`, and returns the argv it was then launched with.
fn shim_launch_argv(version_output: &str) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let argv_file = dir.path().join("argv");
    let harness = dir.path().join("fake-claude");
    std::fs::write(
        &harness,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '%s\\n' '{}'; exit 0; fi\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            version_output.replace('\'', "'\\''"),
            argv_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&harness, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .args(["--model-id", "m1"])
        .args(["--socket", sock.to_str().unwrap()])
        .args(["--dir", dir.path().to_str().unwrap()])
        .args(["--claude-bin", harness.to_str().unwrap()])
        .args(["--prompt", "hello"])
        .env_remove(mcp::RELAY_SOCKET_ENV)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut held = Vec::new();
    let mut hold = || {
        if let Ok((stream, _)) = listener.accept() {
            held.push(stream);
        }
    };
    wait_past(PROCESS_START, "the shim to launch the harness", || {
        hold();
        Ok(argv_file.exists().then_some(()))
    });
    // The fake harness has exited by now, so the shim follows; a stuck one is
    // killed rather than left behind.
    let _ = try_wait("the shim to follow its harness out", || {
        hold();
        Ok(child.try_wait().map_err(|e| e.to_string())?.map(drop))
    });
    let _ = child.kill();
    let _ = child.wait();
    let argv = std::fs::read_to_string(&argv_file)
        .unwrap_or_else(|_| panic!("the shim never launched the harness for {version_output:?}"));
    argv.lines().map(str::to_owned).collect()
}

#[test]
fn the_shim_offers_tools_to_a_claude_of_any_version_that_names_itself() {
    for output in [
        "2.1.296 (Claude Code)",
        "9.0.0 (Claude Code)",
        "9.0.0 (Claude Code)\nWARNING: a later line of noise is not the version",
        format!("9.0.0 (Claude Code)\n{}", "W".repeat(300)).as_str(),
    ] {
        let argv = shim_launch_argv(output);
        assert!(
            argv.iter().any(|arg| arg == "--mcp-config"),
            "{output:?} launched without the tunel tools: {argv:?}"
        );
    }
}

#[test]
fn the_shim_withholds_tools_from_a_binary_that_does_not_name_claude_first() {
    for output in [
        "codex-cli 0.162.1",
        "WARNING: noise first\n2.1.296 (Claude Code)",
        "Claude Code",
    ] {
        let argv = shim_launch_argv(output);
        assert!(
            !argv.iter().any(|arg| arg == "--mcp-config"),
            "{output:?} was given the tunel tools: {argv:?}"
        );
    }
}

/// The daemon's call — coordinator admission and the tool list — on the same
/// rule the shim applies.
#[test]
fn the_daemon_admits_claude_by_its_first_line_not_its_version() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let probe = |output: &str| {
        let harness = dir.path().join("fake-claude");
        std::fs::write(
            &harness,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\nprintf '%s\\n' '{}'\n",
                output.replace('\'', "'\\''")
            ),
        )
        .unwrap();
        std::fs::set_permissions(&harness, std::fs::Permissions::from_mode(0o700)).unwrap();
        mcp::claude_mcp_supported(harness.to_str().unwrap())
    };
    for output in [
        "2.1.296 (Claude Code)",
        "2.2.0 (Claude Code)",
        "2.2.0 (Claude Code)\nWARNING: stderr noise on a later line",
    ] {
        assert!(probe(output), "refused {output:?}");
    }
    let long_noise = format!("2.2.0 (Claude Code)\n{}", "W".repeat(300));
    assert!(
        probe(&long_noise),
        "refused a named first line before long noise"
    );
    for output in [
        "codex-cli 0.162.1",
        "WARNING: noise first\n2.1.296 (Claude Code)",
        "(Claude Code)",
        "2.2.0 beta (Claude Code)",
        "",
    ] {
        assert!(!probe(output), "admitted {output:?}");
    }
}

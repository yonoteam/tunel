#[path = "support/residents.rs"]
mod owned_residents;
use owned_residents::Residents;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait, wait_past, PROCESS_START};
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use tunel_cp::launcher::ChildLauncher;
use tunel_cp::registry::ResidentState;
use tunel_cp::testing::CpBuilder;

/// The helper matches `TraceStore::file_for`: it percent-encodes every byte outside `[A-Za-z0-9_-]` so
/// `trace/<id>` cannot collide with `trace_<id>`. The slash becomes `%2F`, not `_`.
fn encoded_channel_file(channel: &str) -> String {
    let mut flat = String::with_capacity(channel.len());
    for b in channel.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            flat.push(b as char);
        } else {
            flat.push('%');
            flat.push_str(&format!("{b:02X}"));
        }
    }
    format!("{flat}.jsonl")
}

#[test]
fn a_chat_message_is_delivered_to_the_named_resident() {
    let dir = tempfile::tempdir().unwrap();
    let _l = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let residents = Residents::new(launcher.clone(), builder.config().registry_path);
    let store_dir = builder.config().store_dir;
    let cp = builder.bind();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();

    let runner = cp.clone();
    let adapter = std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    let id = cp.start_resident(&proj, &mandate, Some("first")).unwrap();

    wait_past(PROCESS_START, "the resident to start running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    tunel_cp::testing::send_to_resident(&cp, &id, "second turn").unwrap();

    // The fake harness echoes what it read on stdin into its trace records.
    let path = store_dir.join(encoded_channel_file(&format!("trace/{id}")));
    wait("the chat message to reach the resident's trace", || {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        Ok(text.contains("second turn").then_some(()))
    });
    drop(residents);
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap();
}

#[test]
fn send_to_resident_errors_when_no_shim_is_connected() {
    let dir = tempfile::tempdir().unwrap();
    let _l = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(ChildLauncher::default()))
        .bind();

    assert!(tunel_cp::testing::send_to_resident(&cp, "no-such-model", "hello").is_err());
}

/// Without an undelivered acknowledgement, the phone cannot distinguish a disconnected session
/// from a model still processing the message.
#[test]
fn a_chat_to_a_resident_that_is_not_connected_is_acked_as_undelivered() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher, builder.config().registry_path);
    let cp = builder.bind();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    // Use `run_link` because `CpBuilder::bind` already returns an `Arc<Cp>`, while `run` wraps
    // a `Cp` itself. This test needs only the link loop, without a shim or heartbeat.
    std::thread::spawn(move || tunel_cp::testing::run_link(&cp));
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    // Chat is authenticated by the Noise session and device enrolment, without a signature.
    let msg = TunToCp::Inbound {
        device_id: "d1".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(id.clone()),
            seq: 0,
            ts: now_ms(),
            kind: "chat".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "text": "are you there?", "nonce": "n-1" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    for _ in 0..40 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind != "chat_ack" {
            continue;
        }
        let body = frame.body.as_ref().unwrap();
        assert_eq!(body["model_id"], id.as_str());
        // The nonce correlates the acknowledgement with its request even if another
        // conversation is on screen.
        assert_eq!(body["nonce"], "n-1");
        assert_eq!(body["delivered"], serde_json::json!(false));
        assert!(body["reason"].as_str().is_some_and(|r| !r.is_empty()));
        return;
    }
    panic!("no chat_ack reached the tunnel");
}

/// A missing or non-string text field still requires an undelivered acknowledgement when the
/// nonce is readable. The phone supplies the default explanation when no reason is sent. The
/// refusal record must also be queued.
#[test]
fn a_chat_with_no_text_is_acked_undelivered() {
    let cp = CpBuilder::new_temp_collecting();
    tunel_cp::testing::register_resident_in(
        &cp.cfg.registry_path,
        "proj-chat",
        ResidentState::Running,
        &cp.dir.path().join("work"),
    );
    for (nonce, body) in [
        ("n-missing", serde_json::json!({ "nonce": "n-missing" })),
        (
            "n-wrong",
            serde_json::json!({ "text": 7, "nonce": "n-wrong" }),
        ),
    ] {
        tunel_cp::testing::deliver_and_settle(
            &cp.cp,
            "d1",
            Frame {
                v: PROTO_V,
                channel: "chat/proj-chat".into(),
                model_id: Some("proj-chat".into()),
                seq: 0,
                ts: now_ms(),
                kind: "chat".into(),
                content_type: "text/plain".into(),
                body: Some(body),
                blob_ref: None,
                part: None,
                parts: None,
            },
        );
        let ack = wait(&format!("the chat_ack for {nonce}"), || {
            Ok(cp
                .bodies("chat_ack")
                .into_iter()
                .find(|body| body["nonce"] == nonce))
        });
        assert_eq!(ack["model_id"], "proj-chat", "ack: {ack}");
        assert_eq!(ack["delivered"], serde_json::json!(false));
        assert_eq!(ack["reason"], serde_json::Value::Null);
    }
    // This test runs no daemon loop to drain `marks_owed`, so the registry must retain both
    // `MarkKind::Refused` entries for `RefusedCommand::Chat` until they can be appended to the
    // trace.
    let registry = tunel_cp::registry::Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    let owed = &registry.get("proj-chat").unwrap().marks_owed;
    let refusals: Vec<_> = owed
        .iter()
        .filter(|o| {
            matches!(
                o.mark,
                tunel_cp::lifecycle::MarkKind::Refused {
                    command: proto::link::RefusedCommand::Chat,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(refusals.len(), 2, "owed: {owed:?}");
}

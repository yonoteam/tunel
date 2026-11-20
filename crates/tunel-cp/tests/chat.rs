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

/// Mirrors `TraceStore::file_for`'s percent-encoding exactly (see
/// `crates/tunel-cp/src/store.rs`): every byte outside `[A-Za-z0-9_-]` is
/// percent-encoded rather than collapsed, so `trace/<id>` and a literal
/// `trace_<id>` can never collide. Computing this path as `trace_<id>.jsonl`
/// is wrong for exactly that reason — the `/` in `trace/<id>` becomes `%2F`,
/// not `_`.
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

/// A message that cannot be delivered must not look delivered. With no shim
/// ever connected for this id, `send_to_resident` has nothing to write to and
/// must say so rather than reporting success.
#[test]
fn send_to_resident_errors_when_no_shim_is_connected() {
    let dir = tempfile::tempdir().unwrap();
    let _l = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(ChildLauncher::default()))
        .bind();

    assert!(tunel_cp::testing::send_to_resident(&cp, "no-such-model", "hello").is_err());
}

/// Not delivered must not look delivered. Without an ack the phone shows a
/// sent message over a silent screen, which is indistinguishable from a
/// model that is simply thinking — the stop path learned this first, and
/// chat gets the same shape: the outcome is reported rather than left to be
/// inferred from what never arrives.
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
    // Registered, but no shim ever connects for it — `send_to_resident` has
    // nothing to write to.

    // `run_link` rather than `run`: `run` takes `Cp` by value and wraps it in
    // its own `Arc`, which `CpBuilder::bind` has already done here — and this
    // test drives no shim and no heartbeat, so the dial loop `run_link` runs
    // is everything the chat path under test needs.
    std::thread::spawn(move || tunel_cp::testing::run_link(&cp));
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    // Unsigned, like every `chat` frame on the wire: authenticated by the
    // Noise session and the device's enrolment, not by a signature.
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
        // The nonce rides back unchanged: it is what lets the device
        // attribute this ack to the send that produced it, rather than to
        // whichever chat happens to be on screen when the ack arrives.
        assert_eq!(body["nonce"], "n-1");
        assert_eq!(body["delivered"], serde_json::json!(false));
        assert!(body["reason"].as_str().is_some_and(|r| !r.is_empty()));
        return;
    }
    panic!("no chat_ack reached the tunnel");
}

/// A chat that names no text cannot be delivered, but it names the nonce the
/// phone is waiting on, so it is acked undelivered by that nonce rather than
/// left outstanding. The refusal record is written as before. No reason is
/// given: the phone draws its own default sentence for an undelivered chat.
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
    // The refusal records are still owed to the session, as before: this
    // control plane is not the daemon, so they wait on disk to be written.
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

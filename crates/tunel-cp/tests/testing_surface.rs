use tunel_cp::testing::CpBuilder;

/// The public record read must agree with the durable registry. Spell out
/// all fixture fields because `ResidentRecord` has no `Default`.
#[test]
fn record_returns_what_the_registry_holds() {
    use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};

    let t = CpBuilder::new_temp();
    let cfg = t.config();
    let mut reg = Registry::load_or_create(&cfg.registry_path).unwrap();
    reg.insert(ResidentRecord {
        model_id: "m1".into(),
        unit: "unit-m1".into(),
        dir: t.dir.path().to_path_buf(),
        mandate_path: t.dir.path().join("mandate.md"),
        session_id: None,
        state: ResidentState::Running,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 0,
        state_since: 0,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: proto::harness::Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: String::new(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    })
    .unwrap();
    drop(reg); // Release the file lock before the daemon reads the registry.

    let got = t.cp.record("m1").expect("the record just written");
    assert_eq!(got.unit, "unit-m1");
}

/// Open both fixtures over one directory to prove `CpBuilder::open` binds
/// no socket and claims no singleton. Distinct directories would allow both
/// even if the builder incorrectly used `Cp::new`.
#[test]
fn two_test_control_planes_can_exist_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let a = CpBuilder::new(dir.path()).open();
    let b = CpBuilder::new(dir.path()).open();
    assert!(a.record("nothing").is_none());
    assert!(b.record("nothing").is_none());
}

/// Connect to the actual adapter path to distinguish `bind` from `open`.
/// The `testing::connect_shim` helper bypasses that socket file and cannot
/// prove it exists or accepts connections.
#[test]
fn bind_gives_a_real_adapter_socket_a_shim_can_reach() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path());
    let cfg = builder.config();
    let cp = builder.bind();

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    proto::testing::wait(
        "a control plane built through `bind` to accept on its adapter socket",
        || Ok(std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).ok()),
    );
}

/// The builder provides the singleton protection of `Cp::new`. The
/// raw-constructor equivalent is
/// `a_second_daemon_does_not_take_over_a_live_ones_socket` in
/// `tests/daemon.rs`.
#[test]
fn bind_claims_the_singleton_a_second_bind_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let _first = CpBuilder::new(dir.path()).bind();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        CpBuilder::new(dir.path()).bind()
    }));
    assert!(
        result.is_err(),
        "a second `bind` over the same directory must be refused, the way a second `Cp::new` is"
    );
}

/// Test containment behavior because storing a browse root alone does
/// not prove the builder connected it to path validation.
#[test]
fn a_browse_root_gates_containment() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("inside")).unwrap();
    let t = CpBuilder::new_temp_with(|b| b.browse_root(Some(root.path().to_path_buf())));
    // The shared `resolve_within` interpreter rejects relative browse
    // requests, so use an absolute path for the positive control.
    let inside = root.path().join("inside");
    assert!(
        t.list_dir(inside.to_str().unwrap()).is_ok(),
        "a path under the root must list"
    );
    assert!(
        t.list_dir("../outside").is_err(),
        "a path outside the root must be refused; the root is not wired to containment"
    );
}

/// An outbox entry may be evicted before delivery under `OUTBOX_CAP`
/// pressure. The collector must count messages actually sent, rather than
/// messages that were only queued.
#[test]
fn a_message_evicted_from_a_full_outbox_is_not_reported_as_sent() {
    let t = CpBuilder::new_temp();
    let link = t.collect_link();
    for i in 0..(tunel_cp::daemon::OUTBOX_CAP + 8) {
        tunel_cp::testing::record_trace(
            &t.cp,
            "m1",
            serde_json::json!({ "subtype": "note", "i": i }),
        )
        .unwrap();
    }
    link.drain();
    let sent = t.sent();
    assert!(
        sent.len() <= tunel_cp::daemon::OUTBOX_CAP,
        "the collector reported {} messages, more than the outbox can hold",
        sent.len()
    );
}

/// A collector can return too early if a short quiescence window expires
/// before an in-flight record arrives. Publishing one record and immediately
/// querying the collector reproduces the failure: the read returns no records.
#[test]
fn a_published_record_is_read_back_through_the_collector() {
    let t = CpBuilder::new_temp();
    let link = t.collect_link();
    tunel_cp::testing::record_trace(
        &t.cp,
        "m1",
        serde_json::json!({ "subtype": "note", "text": "hello" }),
    )
    .unwrap();

    let bodies = link.bodies("trace");
    assert_eq!(
        bodies,
        vec![serde_json::json!({ "subtype": "note", "text": "hello" })],
        "a record published just before reading must be there, not lost to an early return"
    );
}

/// The collector counts a bodyless matching frame as JSON null. The test writes
/// it directly to the collector socket because production helpers populate the
/// body and cannot construct this case. The test connects before the daemon
/// starts dialing.
#[test]
fn a_bodyless_frame_of_a_tracked_kind_still_counts() {
    let t = CpBuilder::new_temp();
    let link = t.collect_link();
    let mut writer =
        std::os::unix::net::UnixStream::connect(&t.cfg.tunnel_socket).expect("connect");
    let msg = proto::link::CpToTun::Deliver {
        channel: "trace/m1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "trace/m1".into(),
            model_id: Some("m1".into()),
            seq: 1,
            ts: 0,
            kind: "trace".into(),
            content_type: "application/json".into(),
            body: None,
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    use std::io::Write as _;
    writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    writer.flush().unwrap();

    // Direct socket writes bypass `Cp` delivery counters. The collector's
    // usual wait can therefore finish before its reader receives this fixture
    // frame. Poll for this externally injected frame explicitly.
    let bodies = proto::testing::wait("the collector to read the hand-written frame", || {
        let bodies = link.bodies("trace");
        Ok((!bodies.is_empty()).then_some(bodies))
    });
    assert_eq!(
        bodies,
        vec![serde_json::Value::Null],
        "a bodyless frame of a tracked kind must still be counted, as `Null`, \
         not dropped"
    );
}

/// A restart restores pending approvals from the disk mirror, so inspect
/// that mirror rather than the live map. Use `Cp::new` to claim the singleton:
/// one-shot `Cp::open` fixtures do not persist pending requests.
#[test]
fn a_held_request_appears_in_the_disk_mirror() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    register_running(dir.path(), "m1");
    let cp = tunel_cp::daemon::Cp::new(
        cfg.clone(),
        std::sync::Arc::new(tunel_cp::launcher::ChildLauncher::default()),
    )
    .expect("open a persisting control plane");
    let request = tunel_cp::approval::parse_control_request(&serde_json::json!({
        "type": "control_request",
        "request_id": "req-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "ls" },
        },
    }))
    .expect("a well-formed control request");
    tunel_cp::testing::on_approval_requested(&cp, "m1".into(), request).unwrap();

    assert_eq!(
        tunel_cp::testing::pending_on_disk(&cfg.registry_path),
        vec![("m1".into(), "req-1".into())]
    );
}

fn register_running(dir: &std::path::Path, model_id: &str) {
    let mut registry =
        tunel_cp::registry::Registry::load_or_create(&dir.join("registry.json")).unwrap();
    registry
        .insert(tunel_cp::registry::ResidentRecord {
            model_id: model_id.to_string(),
            unit: tunel_cp::launcher::unit_for(model_id),
            dir: std::path::PathBuf::from(format!("/nonexistent/{model_id}")),
            mandate_path: std::path::PathBuf::from(format!("/nonexistent/{model_id}/mandate.md")),
            session_id: None,
            state: tunel_cp::registry::ResidentState::Running,
            last_trace_ts: proto::frame::now_ms(),
            disk_bytes: 0,
            reason: None,
            created_at: proto::frame::now_ms(),
            state_since: proto::frame::now_ms(),
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
}

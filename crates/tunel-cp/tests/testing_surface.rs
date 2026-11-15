use tunel_cp::testing::CpBuilder;

/// `Cp::record` is already the public form of the registry read that
/// `registry_get_for_test` performed. Pinning the equivalence is what makes
/// deleting the seam a rename rather than a change.
///
/// `ResidentRecord` derives no `Default`, so every field is spelled out
/// rather than adding one — this task changes no production code.
#[test]
fn record_returns_what_the_registry_holds() {
    use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};

    let t = CpBuilder::new_temp();
    let cfg = t.config();
    let mut reg = Registry::load_or_create(&cfg.registry_path).unwrap();
    // `insert` saves; the registry has no separate `save` in its public API.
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
    drop(reg); // release the file lock before the daemon reads through it

    let got = t.cp.record("m1").expect("the record just written");
    assert_eq!(got.unit, "unit-m1");
}

/// The builder must open a control plane that binds nothing — no adapter
/// socket, no singleton guard — so several can exist at once in one test
/// process. `Cp::new` claims both; `Cp::open` claims neither. Both control
/// planes share one directory, and therefore one `adapter.sock`: two
/// *different* directories would each get their own singleton guard and this
/// would pass regardless of which constructor `CpBuilder::open` called,
/// proving nothing about which one it actually uses.
#[test]
fn two_test_control_planes_can_exist_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let a = CpBuilder::new(dir.path()).open();
    let b = CpBuilder::new(dir.path()).open();
    assert!(a.record("nothing").is_none());
    assert!(b.record("nothing").is_none());
}

/// `CpBuilder::bind` must give a test the thing `open` deliberately withholds:
/// a real adapter socket on disk, reachable the same way a resident's shim
/// reaches it in production. Connecting to `adapter_socket` directly, rather
/// than through `testing::connect_shim` (which never touches the socket file
/// at all — see its own doc comment), is what actually distinguishes `bind`
/// from `open` here: `open`'s `Cp` has no listener, so the same connect
/// attempt against it fails with "connection refused" / "no such file".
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

/// `bind` claims the singleton guard the same way `Cp::new` does, so a second
/// one over the same config must be refused rather than silently taking over
/// — see `tests/daemon.rs`'s `a_second_daemon_does_not_take_over_a_live_ones_socket`
/// for the equivalent through the raw constructor.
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

/// A browse root given to the builder must gate containment, not merely be
/// stored. The browse tests set it per case and it is the containment
/// boundary, so asserting it was *stored* would pass with it unwired.
#[test]
fn a_browse_root_gates_containment() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("inside")).unwrap();
    let t = CpBuilder::new_temp_with(|b| b.browse_root(Some(root.path().to_path_buf())));
    // `resolve_within` (crates/tunel-cp/src/browse.rs) refuses any relative
    // request outright, so a request under the root has to be the absolute
    // path — the same shape every `tests/browse.rs` case uses.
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

/// The collector must show a dropped message as *not sent*. The outbox evicts
/// under `OUTBOX_CAP` pressure, and the seams this replaces read the queue, so
/// they counted an evicted message as published. This is the behaviour
/// difference that justifies the replacement.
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

/// A single published record must be read back through the collector. This is
/// the plainest possible presence assertion — one record, one read — chosen
/// because it is what a short quiescence window breaks first: a collector
/// that decides "nothing more is coming" before the one message in flight has
/// actually landed reports an empty `records()` and this assertion fails.
/// Kept in the suite as the reproduction the delivery-waiting fix is measured
/// against, not only as a one-off check.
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

/// `bodies()` must count a matching-kind frame even when it carries no body,
/// the way the seam it replaces did (`frame.body.clone().unwrap_or(Null)`).
///
/// Nothing in this codebase publishes a `Deliver` with `body: None` today —
/// every call goes through `frame()` or a `frame_for_*` helper, all of which
/// set `Some(...)`. So this is built directly through the collector's own
/// wire rather than through any production path: the test connects to the
/// bound `tunnel_socket` itself, standing in for the daemon's dial, before
/// anything triggers the real one.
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

    // This frame went straight onto the wire, never through `Cp::publish` or
    // `Cp::queue` — so none of `Cp`'s own delivery counters ever learn it
    // exists, and `bodies()`'s usual wait (exact for everything the daemon
    // itself queues) is satisfied trivially before the collector's background
    // thread has necessarily read the line back off the socket. That is a
    // property of hand-writing a frame `Cp` never produces, not a gap in the
    // daemon's own accounting, so this one call is retried locally instead.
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

/// The disk mirror must agree with the live pending set, because a restart
/// rebuilds the set from it. Asserting through the mirror therefore checks the
/// thing a restart depends on, which reading the in-memory map never did.
///
/// Built through `Cp::new`, not `CpBuilder::new_temp()`/`TestCp`: `save_pending`
/// writes only when the control plane holds the singleton
/// (`crates/tunel-cp/src/daemon.rs`'s `persist_pending = singleton.is_some()`),
/// and `TestCp` is deliberately built through `Cp::open`, which claims neither
/// — see `CpBuilder::open`'s own comment. A `TestCp`-backed version of this test
/// was tried first and failed with an empty mirror even though the request was
/// genuinely held, which is what led here rather than to a weaker assertion.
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

/// A bare registry insert, the same shape `tests/approval.rs`'s own
/// `register_running` writes — duplicated here rather than shared, since each
/// integration-test file is its own compilation unit.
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

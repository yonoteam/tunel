//! Compare daemon-emitted marks with `lifecycle::MarkerBody`, whose unit
//! tests alone cannot verify daemon construction. Capture pending registry
//! marks before draining them, then compare delivered records with typed
//! bodies built from those marks. Field additions, omissions or renames
//! therefore fail at the writer boundary. The app maintains its own trace
//! vocabulary, checked separately through conformance vectors.

use std::sync::Arc;

use proto::link::{RefusalReason, RefusedCommand};
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::lifecycle::{Event, MarkerBody};
use tunel_cp::registry::{Obligation, Registry, ResidentState};
use tunel_cp::testing::{register_resident_with_session as register_at, CpBuilder};

/// The launcher reports gone so reconciliation cannot restore a live state
/// during trace assertions.
struct GoneLauncher;

impl ResidentLauncher for GoneLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Harness {
    cp: Arc<Cp>,
    link: tunel_cp::testing::CollectedLink,
    registry_path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    Harness {
        cp,
        link,
        registry_path,
        _dir: dir,
    }
}

/// Read pending marks before the drain removes them. Keep the registry
/// handle short-lived because its lifetime file lock is also needed by the drain.
fn owed(registry_path: &std::path::Path, model_id: &str) -> Vec<Obligation> {
    Registry::load_or_create(registry_path)
        .unwrap()
        .get(model_id)
        .expect("the record is registered")
        .marks_owed
        .clone()
}

/// The helper includes every `tunel` subtype so failure diagnostics reveal
/// unexpected records rather than only a missing expected subtype.
fn tunel_records(link: &tunel_cp::testing::CollectedLink) -> Vec<serde_json::Value> {
    link.bodies("trace")
        .into_iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tunel"))
        .collect()
}

/// Compare every key and value. In particular, losing `state_since`
/// would substitute drain time for transition time on the app.
#[test]
fn a_drained_mark_is_exactly_the_body_its_type_declares() {
    let h = harness();
    register_at(&h.registry_path, "proj-aaaa", ResidentState::Running);
    {
        let mut registry = Registry::load_or_create(&h.registry_path).unwrap();
        registry.apply("proj-aaaa", &Event::KillConfirmed).unwrap();
    }
    let owed = owed(&h.registry_path, "proj-aaaa");
    assert_eq!(owed.len(), 1, "a confirmed kill owed no mark");
    assert!(
        owed[0].reason.is_none(),
        "the plain case acquired an account, so this test is no longer the plain one"
    );

    tunel_cp::testing::drain_marks_for(&h.cp, "proj-aaaa");

    let records = tunel_records(&h.link);
    assert_eq!(records.len(), 1, "records seen: {records:?}");
    assert_eq!(
        records[0],
        MarkerBody::of(owed[0].mark, owed[0].state_since, owed[0].reason.clone()).to_body(),
        "the daemon writes a marker the declared type does not describe"
    );
}

/// The daemon preserves the reason from `Event::ConnectionRefused` on a
/// `Starting` record. It explains why the unverified connection caused
/// `Stopped`, which state alone cannot distinguish from other endings.
#[test]
fn a_drained_mark_carries_its_account_where_the_type_says_it_does() {
    let h = harness();
    register_at(&h.registry_path, "proj-bbbb", ResidentState::Starting);
    {
        let mut registry = Registry::load_or_create(&h.registry_path).unwrap();
        registry
            .apply("proj-bbbb", &Event::ConnectionRefused)
            .unwrap();
    }
    let owed = owed(&h.registry_path, "proj-bbbb");
    assert_eq!(owed.len(), 1);
    let account = owed[0]
        .reason
        .clone()
        .expect("a refused connection is the one mark with an account");

    tunel_cp::testing::drain_marks_for(&h.cp, "proj-bbbb");

    let records = tunel_records(&h.link);
    assert_eq!(records.len(), 1, "records seen: {records:?}");
    assert_eq!(
        records[0]["reason"],
        serde_json::json!(account),
        "the only account of a refused connection did not reach the trace"
    );
    assert_eq!(
        records[0],
        MarkerBody::of(owed[0].mark, owed[0].state_since, owed[0].reason.clone()).to_body(),
    );
}

/// Serialize refusal command and reason flat beside `subtype` on the wire.
/// The nested `MarkKind::Refused` representation belongs only in the registry.
#[test]
fn a_drained_refusal_is_flat_on_the_wire_and_nested_in_the_registry() {
    let h = harness();
    register_at(&h.registry_path, "proj-cccc", ResidentState::Running);
    {
        let mut registry = Registry::load_or_create(&h.registry_path).unwrap();
        registry
            .owe_refusal(
                "proj-cccc",
                RefusedCommand::ApprovalResponse,
                RefusalReason::UnknownField,
            )
            .unwrap();
    }
    let owed = owed(&h.registry_path, "proj-cccc");
    assert_eq!(owed.len(), 1);
    assert_eq!(
        serde_json::to_value(owed[0].mark).unwrap(),
        serde_json::json!({
            "refused": {"command": "approval_response", "because": "unknown_field"}
        }),
    );

    tunel_cp::testing::drain_marks_for(&h.cp, "proj-cccc");

    let records = tunel_records(&h.link);
    assert_eq!(records.len(), 1, "records seen: {records:?}");
    assert_eq!(
        records[0],
        MarkerBody::of(owed[0].mark, owed[0].state_since, owed[0].reason.clone()).to_body(),
        "the daemon writes a refusal the declared type does not describe"
    );
    assert_eq!(records[0]["subtype"], serde_json::json!("refused"));
    assert_eq!(
        records[0]["command"],
        serde_json::json!("approval_response")
    );
    assert_eq!(records[0]["because"], serde_json::json!("unknown_field"));
}

/// Every emitted marker subtype must belong to `MarkDetail::SUBTYPES` so the
/// writer cannot introduce an undeclared trace word.
#[test]
fn every_subtype_the_daemon_writes_is_one_the_vocabulary_declares() {
    let h = harness();
    register_at(&h.registry_path, "proj-dddd", ResidentState::Starting);
    {
        let mut registry = Registry::load_or_create(&h.registry_path).unwrap();
        registry
            .apply("proj-dddd", &Event::RestartDeclared)
            .unwrap();
        registry
            .owe_refusal(
                "proj-dddd",
                RefusedCommand::Notify,
                RefusalReason::WrongType,
            )
            .unwrap();
        registry.apply("proj-dddd", &Event::KillConfirmed).unwrap();
    }
    tunel_cp::testing::drain_marks_for(&h.cp, "proj-dddd");

    let subtypes: Vec<String> = tunel_records(&h.link)
        .iter()
        .map(|r| r["subtype"].as_str().expect("a subtype word").to_string())
        .collect();
    assert!(
        !subtypes.is_empty(),
        "nothing was drained, so this test asserts over an empty set"
    );
    for subtype in &subtypes {
        assert!(
            tunel_cp::lifecycle::MarkDetail::SUBTYPES.contains(&subtype.as_str()),
            "the daemon wrote {subtype:?}, which the declared vocabulary does not hold: {:?}",
            tunel_cp::lifecycle::MarkDetail::SUBTYPES
        );
    }
}

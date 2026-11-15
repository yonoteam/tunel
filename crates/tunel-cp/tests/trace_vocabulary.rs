//! What the control plane's own trace records actually say, against the type
//! that declares it.
//!
//! The trace body vocabulary is the largest hand-mirrored surface in this
//! system: the phone holds its own table of the same words, and until this
//! round the only statement that the two agreed was a sentence of prose on
//! each side — one of which had already gone stale naming a file that moved.
//! `lifecycle::MarkerBody` is the Rust half of that statement, and the unit
//! tests beside it pin what the type writes.
//!
//! This file pins the thing a unit test cannot reach: that the **daemon**
//! writes what the type says. The marker is assembled in `daemon/held_import.rs`
//! from an obligation the registry hands it, so the type and the writer are two
//! producers of one shape, and a reader of a stored trace has no way to tell
//! which of them drifted. Each test below takes the obligation the registry
//! actually holds, drains it, and compares the record that crossed the link
//! against the body the type builds from that same obligation — so a field
//! added, renamed or dropped on either side fails here.

use std::sync::Arc;

use proto::link::{RefusalReason, RefusedCommand};
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::lifecycle::{Event, MarkerBody};
use tunel_cp::registry::{Obligation, Registry, ResidentState};
use tunel_cp::testing::{register_resident_with_session as register_at, CpBuilder};

/// Reports every unit gone, so nothing here can be undone by a reconciliation
/// pass deciding a record's resident is still alive.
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

/// A bound control plane with a collector on its link, and a registry path a
/// test can open for itself.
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

/// The obligations a record is currently holding. Read before the drain,
/// because the drain strikes them off — and read through its own short-lived
/// `Registry`, since one holds the registry's file lock for its whole
/// lifetime and the drain needs it.
fn owed(registry_path: &std::path::Path, model_id: &str) -> Vec<Obligation> {
    Registry::load_or_create(registry_path)
        .unwrap()
        .get(model_id)
        .expect("the record is registered")
        .marks_owed
        .clone()
}

/// Every `tunel` record the link carried, oldest first, whatever its subtype
/// — so a failure says what did arrive rather than only that something did
/// not.
fn tunel_records(link: &tunel_cp::testing::CollectedLink) -> Vec<serde_json::Value> {
    link.bodies("trace")
        .into_iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tunel"))
        .collect()
}

/// The plain case: a transition that owes a mark and nothing to explain. Every
/// key, by value — a marker that grew one would be a field the phone has no
/// rule for, and one that lost `state_since` would put the record at the time
/// it was drained rather than the time it happened.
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

/// The one cell of the table that carries an account. `reason` is a sentence
/// this server wrote and a person is shown as it stands, and it is the only
/// thing that says why a launch which never connected was disbelieved rather
/// than merely lost — so it has to survive the drain and land under that key.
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

/// A refusal's two machine words sit flat beside `refused`, which is the shape
/// the phone reads — not the `{"refused":{…}}` its own serde produces for the
/// registry file it waited in. Reading one of those for the other is what the
/// two types exist to make impossible, and this is where the two shapes meet.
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
    // What the registry file holds, which is not what the wire holds.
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

/// Whatever a mark is, the word it reaches the phone under is one of the eight
/// this module declares. A subtype outside that list is a record the client
/// has no rule for at all, which it draws as nothing.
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

//! Minting a resident id, and the reservation that makes it unique.
//!
//! A model id names three things at once: the record in the registry, the
//! systemd unit, and the trace channel. Two residents that share one share all
//! three — so a collision does not merely confuse a listing, it points an
//! irreversible `forget` at a transcript nobody asked to lose.

use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use std::path::{Path, PathBuf};
use tunel_cp::registry::{
    model_id_with_suffix, NativeAdmission, NativeKey, NativeObservation, Registry, ReserveError,
    ResidentRecord, ResidentState, ID_SUFFIX_BYTES, MAX_MINTED_ID_LEN,
};

struct TestRegistry {
    dir: tempfile::TempDir,
    reg: Registry,
}

impl TestRegistry {
    fn path(&self) -> PathBuf {
        self.dir.path().join("registry.json")
    }

    /// Drops this registry's file lock and reads the file back, the way the
    /// one-shot CLI does from another process entirely.
    fn reread(self) -> Registry {
        let path = self.path();
        drop(self.reg);
        Registry::load_or_create(&path).unwrap()
    }
}

impl std::ops::Deref for TestRegistry {
    type Target = Registry;
    fn deref(&self) -> &Registry {
        &self.reg
    }
}

impl std::ops::DerefMut for TestRegistry {
    fn deref_mut(&mut self) -> &mut Registry {
        &mut self.reg
    }
}

fn test_registry() -> TestRegistry {
    let dir = tempfile::tempdir().unwrap();
    let reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    TestRegistry { dir, reg }
}

/// The record a reservation inserts. Every field but `model_id` and `dir` is a
/// value no assertion here depends on.
fn record_in(dir: &Path) -> impl FnMut(&str) -> ResidentRecord + '_ {
    move |model_id: &str| ResidentRecord {
        model_id: model_id.to_string(),
        unit: tunel_cp::launcher::unit_for(model_id),
        dir: dir.to_path_buf(),
        mandate_path: dir.join("agents/mandate.md"),
        session_id: None,
        state: ResidentState::Starting,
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
    }
}

/// The suffix, without the stem in front of it.
fn suffix_of(id: &str) -> &str {
    id.rsplit('-').next().unwrap()
}

/// Driven through a suffix the test chooses, not through chance: a test that
/// waits for two random ids to collide is a test that passes for the wrong
/// reason nearly every time it runs.
#[test]
fn a_taken_id_is_never_handed_out_twice() {
    let mut reg = test_registry();
    let alpha = PathBuf::from("/projects/alpha");
    let beta = PathBuf::from("/projects/beta");
    let suffix = [0x11u8; ID_SUFFIX_BYTES];

    let first = reg
        .reserve_from(&alpha, [suffix], record_in(&alpha))
        .expect("the first reservation of this id");

    // The same stem and the same suffix, offered for a resident that would be
    // recorded against a different directory — which is what a collision
    // actually looks like once two projects sanitise to one stem.
    let again = reg
        .reserve_from(&alpha, [suffix], record_in(&beta))
        .expect_err("a second reservation of a held id");

    assert!(matches!(again, ReserveError::Taken), "{again:?}");
    // The refusal did not overwrite the record that owns the id. This is the
    // consequence that matters: the loser of a collision would otherwise point
    // at the winner's unit and the winner's trace.
    assert_eq!(reg.get(&first).unwrap().dir, alpha);
    assert_eq!(reg.list().len(), 1, "the refused attempt left a record");
}

/// A collision must cost a retry, not a failed launch.
#[test]
fn a_reservation_walks_past_a_taken_id_to_a_free_one() {
    let mut reg = test_registry();
    let alpha = PathBuf::from("/projects/alpha");
    let taken = [0x22u8; ID_SUFFIX_BYTES];
    let free = [0x33u8; ID_SUFFIX_BYTES];

    let first = reg
        .reserve_from(&alpha, [taken], record_in(&alpha))
        .expect("the first reservation");
    let second = reg
        .reserve_from(&alpha, [taken, free], record_in(&alpha))
        .expect("a reservation offered a taken id and then a free one");

    assert_ne!(first, second);
    assert_eq!(second, model_id_with_suffix(&alpha, &free));
    assert_eq!(reg.list().len(), 2);
}

/// The id is returned only once its record is written — otherwise the window
/// between minting and inserting is a window in which a second mint, in the
/// CLI's process, hands out the same id.
#[test]
fn a_reserved_id_is_already_recorded_when_it_is_returned() {
    let mut reg = test_registry();
    let alpha = PathBuf::from("/projects/alpha");
    let id = reg.reserve(&alpha, record_in(&alpha)).unwrap();
    assert_eq!(reg.get(&id).expect("the record just reserved").dir, alpha);

    // On disk, not only in memory: the one-shot CLI reads this file in another
    // process and has nothing else to go on.
    let reread = reg.reread();
    assert_eq!(reread.get(&id).expect("the record on disk").dir, alpha);
}

#[test]
fn a_model_id_is_wide_enough_to_make_collision_impractical() {
    let mut reg = test_registry();
    let alpha = PathBuf::from("/projects/alpha");
    let id = reg.reserve(&alpha, record_in(&alpha)).unwrap();
    let suffix = suffix_of(&id);
    // Two bytes is about 7% collision after 100 launches in one stem, and a
    // collision reuses the trace channel and the unit name — so an
    // irreversible `forget` can destroy the wrong transcript.
    assert!(suffix.len() >= 8, "suffix was {suffix:?}");
    assert!(
        suffix.chars().all(|c| c.is_ascii_hexdigit()),
        "suffix was {suffix:?}"
    );
}

/// Residents launched in one directory get different ids in practice, not only
/// in principle. Two hundred of them is where the old two-byte suffix was
/// almost certain to hand one out twice.
#[test]
fn many_residents_in_one_directory_all_get_distinct_ids() {
    let mut reg = test_registry();
    let alpha = PathBuf::from("/projects/alpha");
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..200 {
        ids.insert(reg.reserve(&alpha, record_in(&alpha)).unwrap());
    }
    assert_eq!(ids.len(), 200);
    assert_eq!(reg.list().len(), 200);
}

/// The id becomes a systemd unit name and a key a phone may name in a frame,
/// and both are bounded. A directory name is not, so the stem is what yields.
///
/// Measured against the tunnel's own guard rather than a copy of its ceiling,
/// for the reason `tunneld` is a dev-dependency here at all: an id this crate
/// mints and the tunnel then refuses is a session no phone can ask to be
/// notified about, and two constants agreeing today is not a guarantee.
#[test]
fn an_absurd_directory_name_still_mints_a_usable_id() {
    let mut reg = test_registry();
    let dir = PathBuf::from(format!("/projects/{}", "x".repeat(400)));
    let id = reg.reserve(&dir, record_in(&dir)).unwrap();

    assert!(
        id.len() <= MAX_MINTED_ID_LEN,
        "a minted id was {} characters: {id}",
        id.len()
    );
    assert!(
        tunneld::registry::valid_model_id(&id),
        "the tunnel refuses an id this crate minted: {id}"
    );
    assert!(
        tunel_cp::launcher::validate_unit_name(&tunel_cp::launcher::unit_for(&id)).is_ok(),
        "{id}"
    );
    // The stem still says which directory it came from, and the suffix is
    // still whole — a cap that ate the suffix would be a cap that reinstated
    // the collision.
    assert!(id.starts_with("xxxx"), "{id}");
    assert!(suffix_of(&id).len() >= 8, "{id}");
}

/// A stem cut to length must not end in the separator, or the id reads as
/// though its suffix were the whole of it.
#[test]
fn a_cut_stem_does_not_leave_a_dangling_separator() {
    let mut reg = test_registry();
    // Every other character is a separator, so a cut at any cap either lands on
    // one or immediately after one.
    let dir = PathBuf::from(format!("/projects/{}", "y-".repeat(200)));
    let id = reg.reserve(&dir, record_in(&dir)).unwrap();
    assert!(!id.contains("--"), "{id}");
    assert!(id.len() <= MAX_MINTED_ID_LEN, "{id}");
    assert!(suffix_of(&id).len() >= 8, "{id}");
}

fn owner_for_native_adoption(reg: &mut Registry, dir: &Path) -> String {
    let owner = reg
        .reserve_named(
            dir,
            "Owner",
            None,
            proto::payload::ResidentOrigin::Operator,
            proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            record_in(dir),
        )
        .unwrap();
    reg.set_session_id(&owner, "harness-session-1").unwrap();
    owner
}

fn native_key(owner: &str) -> NativeKey {
    NativeKey {
        execution_owner_id: owner.to_string(),
        harness_session_id: "harness-session-1".into(),
        native_agent_id: "agent-7".into(),
    }
}

fn native_observation(
    scope: NativeExecutionScope,
    state: NativeState,
    new_activation: bool,
) -> NativeObservation {
    NativeObservation {
        scope,
        state,
        capabilities: NativeCapabilities::default(),
        display_name_hint: None,
        reported_cwd: None,
        new_activation,
    }
}

#[test]
fn the_same_native_key_reuses_its_minted_row_and_generation() {
    let mut reg = test_registry();
    let dir = PathBuf::from("/projects/native-owner");
    let owner = owner_for_native_adoption(&mut reg, &dir);
    let key = native_key(&owner);
    let first = reg
        .adopt_native(
            key.clone(),
            native_observation(NativeExecutionScope::OwnerUnit, NativeState::Running, false),
            |_| NativeAdmission::Allowed,
        )
        .unwrap();
    let repeated = reg
        .adopt_native(
            key,
            native_observation(NativeExecutionScope::OwnerUnit, NativeState::Running, false),
            |_| NativeAdmission::Allowed,
        )
        .unwrap();

    assert_eq!(first, repeated);
    assert_eq!(reg.list().len(), 2, "one owner and one stable native row");
    let row = reg.get(&first.0).unwrap();
    assert_eq!(row.parent_id.as_deref(), Some(owner.as_str()));
    assert_eq!(row.origin, proto::payload::ResidentOrigin::Native);
    assert_eq!(row.execution.kind, proto::payload::ExecutionKind::Native);
    assert_eq!(row.execution.execution_owner_id, owner);
    assert_eq!(row.execution.authority_owner_id, owner);
    assert_eq!(
        row.name,
        format!("claude-code · {}", &first.0[7..11]),
        "the fallback name uses the harness label and opaque id prefix"
    );
}

#[test]
fn a_new_native_activation_increments_and_fences_the_old_generation() {
    let mut reg = test_registry();
    let dir = PathBuf::from("/projects/native-generation");
    let owner = owner_for_native_adoption(&mut reg, &dir);
    let first = reg
        .adopt_native(
            native_key(&owner),
            native_observation(NativeExecutionScope::Remote, NativeState::Running, false),
            |_| NativeAdmission::Allowed,
        )
        .unwrap();
    let next = reg
        .adopt_native(
            native_key(&owner),
            native_observation(NativeExecutionScope::Remote, NativeState::Running, true),
            |_| NativeAdmission::Allowed,
        )
        .unwrap();

    assert_eq!(first.0, next.0, "the conversation id stays stable");
    assert_eq!(
        next.1,
        first.1 + 1,
        "new activation advances its generation"
    );
    assert!(!reg.is_current_native_generation(&first.0, first.1));
    assert!(reg.is_current_native_generation(&next.0, next.1));
}

#[test]
fn a_native_key_cannot_claim_a_foreign_harness_session() {
    let mut reg = test_registry();
    let dir = PathBuf::from("/projects/foreign-session");
    let owner = owner_for_native_adoption(&mut reg, &dir);
    let mut key = native_key(&owner);
    key.harness_session_id = "another-session".into();

    let error = reg
        .adopt_native(
            key,
            native_observation(
                NativeExecutionScope::Unknown,
                NativeState::Discovered,
                false,
            ),
            |_| NativeAdmission::Allowed,
        )
        .expect_err("a native event outside the authenticated owner's session tree");
    assert!(error.to_string().contains("session"), "{error}");
    assert_eq!(reg.list().len(), 1, "the refusal creates no child row");
}

#[test]
fn a_trusted_tombstone_verdict_refuses_native_revival() {
    let mut reg = test_registry();
    let dir = PathBuf::from("/projects/tombstoned-native");
    let owner = owner_for_native_adoption(&mut reg, &dir);
    let key = native_key(&owner);

    let error = reg
        .adopt_native(
            key,
            native_observation(NativeExecutionScope::Unknown, NativeState::Running, false),
            |_| NativeAdmission::Tombstoned,
        )
        .expect_err("the trusted store reports that this native key is retired");
    assert!(error.to_string().contains("tombstoned"), "{error}");
    assert_eq!(reg.list().len(), 1, "a tombstoned native key adds no row");
}

#[test]
fn native_projection_uses_native_state_and_owner_workspace_without_claiming_a_root() {
    let mut reg = test_registry();
    let owner_dir = PathBuf::from("/projects/native-projection-owner");
    let owner = owner_for_native_adoption(&mut reg, &owner_dir);
    let (model_id, _) = reg
        .adopt_native(
            native_key(&owner),
            NativeObservation {
                scope: NativeExecutionScope::Remote,
                state: NativeState::Discovered,
                capabilities: NativeCapabilities::default(),
                display_name_hint: Some("  Native child  ".into()),
                reported_cwd: Some(PathBuf::from("/reported/native/cwd")),
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap();

    let child = reg.get(&model_id).unwrap();
    assert_eq!(child.name, "Native child");
    assert_eq!(
        child.dir, owner_dir,
        "ancestry supplies workspace grouping only"
    );
    assert!(child.unit.is_empty(), "native work has no independent unit");
    assert_eq!(
        child.execution.reported_cwd.as_deref(),
        Some(std::path::Path::new("/reported/native/cwd")),
        "reported cwd is metadata rather than a security root"
    );

    let activity = reg.models_body();
    let owner_row = activity.models.iter().find(|row| row.id == owner).unwrap();
    let native_row = activity
        .models
        .iter()
        .find(|row| row.id == model_id)
        .unwrap();
    assert_eq!(native_row.state, "discovered");
    assert_eq!(native_row.dir, owner_dir.to_string_lossy());
    assert_eq!(native_row.workspace_id, owner_row.workspace_id);
    assert!(!native_row.native_capabilities.unwrap().file_root);
    let projected = serde_json::to_string(native_row).unwrap();
    assert!(
        !projected.contains("reported_cwd") && !projected.contains("/reported/native/cwd"),
        "reported cwd is not exposed as a file root: {projected}"
    );
}

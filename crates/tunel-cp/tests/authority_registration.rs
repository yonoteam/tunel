use std::fs;
use std::path::Path;

use tunel_cp::grant::{
    AuthorityPolicy, GrantOperation, GrantPhase, GrantStore, GrantTransitionEffect,
    GrantTransitionEvidence, PolicyInput, ResolvedSandbox,
};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};

fn record(model_id: &str, dir: &Path) -> ResidentRecord {
    ResidentRecord {
        model_id: model_id.to_string(),
        unit: format!("resident-{model_id}.service"),
        dir: dir.to_path_buf(),
        mandate_path: dir.join("agents/mandate.md"),
        session_id: None,
        state: ResidentState::Starting,
        last_trace_ts: 1,
        disk_bytes: 0,
        reason: None,
        created_at: 1,
        state_since: 1,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: proto::harness::Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: "alpha".to_string(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    }
}

fn baseline(root: &Path) -> AuthorityPolicy {
    AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![root.to_path_buf()],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap()
}

#[test]
fn legacy_migrated_row_has_unknown_effective_authority_and_cannot_delegate() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let path = temp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry.insert(record("legacy", &dir)).unwrap();

    let row = registry.get("legacy").unwrap();
    assert!(row.execution.authority.effective.is_none());
    assert!(!row.execution.authority.can_delegate());
}

#[test]
fn pre_authority_record_deserializes_as_unknown_not_as_a_delegable_default() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let mut legacy = serde_json::to_value(record("legacy-json", &dir)).unwrap();
    legacy["execution"]
        .as_object_mut()
        .unwrap()
        .remove("authority");

    let migrated: ResidentRecord = serde_json::from_value(legacy).unwrap();
    assert!(migrated.execution.authority.effective.is_none());
    assert!(!migrated.execution.authority.can_delegate());
}

#[test]
fn only_matching_current_generation_revision_and_resolved_sandbox_register_effective_policy() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let path = temp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry.insert(record("current", &dir)).unwrap();
    let policy = baseline(&dir);
    registry
        .set_launch_authority("current", "generation-2", policy.clone())
        .unwrap();

    assert!(!registry
        .register_authority(
            "current",
            "generation-1",
            &policy.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    assert!(!registry
        .register_authority(
            "current",
            "generation-2",
            "revision-from-another-launch",
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    assert!(!registry
        .register_authority(
            "current",
            "generation-2",
            &policy.revision,
            ResolvedSandbox::Unknown,
        )
        .unwrap());
    assert!(registry
        .get("current")
        .unwrap()
        .execution
        .authority
        .effective
        .is_none());

    assert!(registry
        .register_authority(
            "current",
            "generation-2",
            &policy.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    assert!(registry
        .get("current")
        .unwrap()
        .execution
        .authority
        .can_delegate());
}

#[test]
fn constrained_codex_sandbox_is_intersected_before_registration_can_authorize_child() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let codex_root = workspace.join("codex-root");
    fs::create_dir_all(&codex_root).unwrap();
    let path = temp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    let mut row = record("codex", &workspace);
    row.harness = proto::harness::Harness::Codex;
    registry.insert(row).unwrap();
    let launch_policy = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![workspace.clone()],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unknown,
    })
    .unwrap();
    registry
        .set_launch_authority("codex", "g-1", launch_policy.clone())
        .unwrap();

    assert!(registry
        .register_authority(
            "codex",
            "g-1",
            &launch_policy.revision,
            ResolvedSandbox::Restricted {
                writable_roots: vec![codex_root.clone()],
            },
        )
        .unwrap());
    let effective = registry
        .get("codex")
        .unwrap()
        .execution
        .authority
        .effective
        .as_ref()
        .unwrap();
    let child = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![codex_root],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap();
    let too_wide = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![workspace],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap();

    assert!(child.is_subset_of(effective));
    assert!(!too_wide.is_subset_of(effective));
}

#[test]
fn staging_desired_grant_keeps_only_the_registered_effective_policy_authoritative() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let requested = temp.path().join("outside");
    let path = temp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry.insert(record("owner", &dir)).unwrap();
    let old = baseline(&dir);
    registry
        .set_launch_authority("owner", "generation-1", old.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            "owner",
            "generation-1",
            &old.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());

    let operation = GrantOperation::new(
        "owner".into(),
        "generation-1".into(),
        requested.clone(),
        old.revision.clone(),
        old.clone(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    let operation_id = operation.id.clone();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    store.request(operation).unwrap();
    let effect = store
        .compare_and_set(
            &operation_id,
            GrantPhase::ApprovedDesired,
            GrantPhase::StoppingOld,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .unwrap();
    assert_eq!(effect, GrantTransitionEffect::EnterReconfiguring);

    let authority = &registry.get("owner").unwrap().execution.authority;
    assert!(authority.can_delegate());
    assert_eq!(authority.effective.as_ref().unwrap().revision, old.revision);
    assert_eq!(
        store.authorization_policy(&operation_id).unwrap().revision,
        old.revision
    );
    assert!(!store
        .authorization_policy(&operation_id)
        .unwrap()
        .writable_roots
        .contains(&requested));
    assert!(store
        .get(&operation_id)
        .unwrap()
        .desired_policy
        .writable_roots
        .contains(&requested));
    assert_ne!(
        store.get(&operation_id).unwrap().desired_revision,
        old.revision
    );
}

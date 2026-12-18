use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tunel_cp::grant::{
    AuthorityPolicy, GrantOperation, GrantPhase, GrantRequestResult, GrantResolution, GrantStore,
    GrantTransitionEffect, GrantTransitionEvidence, PolicyInput, ResolvedSandbox,
};

fn policy(root: &Path) -> AuthorityPolicy {
    fs::create_dir_all(root).unwrap();
    AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![root.to_path_buf()],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap()
}

fn operation(base: &Path) -> GrantOperation {
    let old = policy(&base.join("workspace"));
    GrantOperation::new(
        "owner-1".into(),
        "generation-1".into(),
        base.join("extra"),
        old.revision.clone(),
        old,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap()
}

#[test]
fn a_hard_stop_can_cancel_an_approved_but_not_started_grant() {
    let temp = tempfile::tempdir().unwrap();
    let op = operation(&temp.path().join("home"));
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    store.request(op.clone()).unwrap();
    assert_eq!(
        store
            .compare_and_set(
                &op.id,
                GrantPhase::ApprovedDesired,
                GrantPhase::Failed,
                GrantTransitionEvidence::NoProcessesRemain,
            )
            .unwrap(),
        GrantTransitionEffect::ConfirmedStopped,
    );
    assert_eq!(store.get(&op.id).unwrap().phase, GrantPhase::Failed);
}

#[test]
fn operation_is_bound_to_owner_path_current_generation_and_revisions() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let op = operation(&base);
    assert_eq!(op.owner_id, "owner-1");
    assert_eq!(op.owner_generation, "generation-1");
    assert_eq!(op.requested_root, base.join("extra"));
    assert_eq!(op.effective_revision, op.effective_policy.revision);
    assert!(!op.desired_revision.is_empty());

    let other = GrantOperation::new(
        "owner-2".into(),
        op.owner_generation.clone(),
        op.requested_root.clone(),
        op.effective_revision.clone(),
        op.effective_policy.clone(),
        op.approved_readonly_pins.clone(),
        op.owner_harness,
        op.replacement_generation.clone(),
    )
    .unwrap();
    assert_ne!(other.id, op.id);
    let other_generation = GrantOperation::new(
        op.owner_id.clone(),
        "generation-3".into(),
        op.requested_root.clone(),
        op.effective_revision.clone(),
        op.effective_policy.clone(),
        op.approved_readonly_pins.clone(),
        op.owner_harness,
        "generation-4".into(),
    )
    .unwrap();
    assert_ne!(other_generation.id, op.id);
}

#[test]
fn operation_compiles_only_the_exact_enumerated_expansion_and_binds_desired_revision() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let requested = home.join("project");
    let ssh = requested.join(".ssh");
    let credentials = requested.join(".credentials");
    fs::create_dir_all(&ssh).unwrap();
    fs::create_dir_all(&credentials).unwrap();
    let old = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![home.clone()],
        readonly_pins: vec![ssh.clone(), credentials.clone()],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap();
    let expected = old
        .expand_root(&requested, std::slice::from_ref(&ssh))
        .unwrap();
    let op = GrantOperation::new(
        "owner".into(),
        "generation-1".into(),
        requested.clone(),
        old.revision.clone(),
        old.clone(),
        vec![ssh.clone()],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    assert_eq!(op.desired_policy, expected);
    assert!(op.desired_policy.writable_roots.contains(&requested));
    assert!(op.desired_policy.readonly_pins.contains(&credentials));
    assert!(!op.desired_policy.readonly_pins.contains(&ssh));

    let unrelated = temp.path().join("unrelated");
    fs::create_dir_all(&unrelated).unwrap();
    let mut forged_extra_root = op.clone();
    let mut roots = forged_extra_root.desired_policy.writable_roots.clone();
    roots.push(unrelated);
    forged_extra_root.desired_policy = AuthorityPolicy::compile(PolicyInput {
        writable_roots: roots,
        readonly_pins: forged_extra_root.desired_policy.readonly_pins.clone(),
        permanent_exclusions: forged_extra_root
            .desired_policy
            .permanent_exclusions
            .clone(),
        sandbox: forged_extra_root.desired_policy.sandbox.clone(),
    })
    .unwrap();
    forged_extra_root.desired_revision = forged_extra_root.desired_policy.revision.clone();

    let mut forged_pin_lift = op.clone();
    forged_pin_lift.desired_policy = AuthorityPolicy::compile(PolicyInput {
        writable_roots: forged_pin_lift.desired_policy.writable_roots.clone(),
        readonly_pins: vec![],
        permanent_exclusions: forged_pin_lift.desired_policy.permanent_exclusions.clone(),
        sandbox: forged_pin_lift.desired_policy.sandbox.clone(),
    })
    .unwrap();
    forged_pin_lift.desired_revision = forged_pin_lift.desired_policy.revision.clone();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    assert!(store.request(forged_extra_root).is_err());
    assert!(store.request(forged_pin_lift).is_err());

    let other_pin_selection = GrantOperation::new(
        "owner".into(),
        "generation-1".into(),
        requested,
        old.revision.clone(),
        old.clone(),
        vec![credentials],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    store.request(op.clone()).unwrap();
    assert_ne!(op.desired_revision, other_pin_selection.desired_revision);
    assert_ne!(op.id, other_pin_selection.id);
    assert!(store.request(other_pin_selection).is_err());
}

#[test]
fn codex_rejects_constrained_expansion_even_when_the_old_roots_cover_it() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let requested = temp.path().join("extra");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&requested).unwrap();
    let old = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![workspace.clone()],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Restricted {
            writable_roots: vec![workspace.clone(), requested.clone()],
        },
    })
    .unwrap();
    let result = GrantOperation::new(
        "owner".into(),
        "generation-1".into(),
        requested,
        old.revision.clone(),
        old,
        vec![],
        proto::harness::Harness::Codex,
        "generation-2".into(),
    );
    assert!(matches!(
        result,
        Err(tunel_cp::grant::GrantOperationError::Policy(
            tunel_cp::grant::GrantPolicyRefusal::HarnessConfigurationUnsupported
        ))
    ));
}

#[test]
fn duplicate_request_reuses_stable_operation_and_reload_preserves_all_phases() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let path = GrantStore::path_under_store(&temp.path().join("store"));
    let op = operation(&base);
    let id = op.id.clone();
    {
        let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
        assert_eq!(
            store.request(op.clone()).unwrap(),
            GrantRequestResult::Created(id.clone())
        );
        assert_eq!(
            store.request(op.clone()).unwrap(),
            GrantRequestResult::Existing(id.clone())
        );
        let flow = [
            (GrantPhase::ApprovedDesired, GrantPhase::StoppingOld),
            (GrantPhase::StoppingOld, GrantPhase::StartingNew),
            (GrantPhase::StartingNew, GrantPhase::AwaitingRegistration),
        ];
        for (from, to) in flow {
            let evidence = match (from, to) {
                (GrantPhase::StoppingOld, GrantPhase::StartingNew) => {
                    GrantTransitionEvidence::OldGenerationStopped
                }
                (GrantPhase::StartingNew, GrantPhase::AwaitingRegistration) => {
                    GrantTransitionEvidence::ReplacementMayHaveStarted
                }
                _ => GrantTransitionEvidence::NoAdditionalEvidence,
            };
            store.compare_and_set(&id, from, to, evidence).unwrap();
        }
        assert_eq!(
            store.get(&id).unwrap().phase,
            GrantPhase::AwaitingRegistration
        );
    }
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    assert_eq!(
        store.get(&id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );
    assert_eq!(store.request(op).unwrap(), GrantRequestResult::Existing(id));
    assert!(path.starts_with(temp.path().join("store/control")));
}

#[test]
fn duplicate_operation_id_with_a_different_resumable_session_is_a_collision() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut first = operation(&base);
    first.resumable_session = Some("session-a".into());
    let mut second = first.clone();
    second.resumable_session = Some("session-b".into());

    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    store.request(first).unwrap();
    assert!(store
        .request(second)
        .unwrap_err()
        .to_string()
        .contains("identity collision"));
}

#[test]
fn grant_files_are_owner_only_and_versioned_records_reject_unknown_fields() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let store_dir = temp.path().join("store");
    let mut store = GrantStore::open(&store_dir).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    store.request(op).unwrap();
    let path = GrantStore::path_under_store(&store_dir);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(json["version"], 2);
    let operation = json["operations"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    operation["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<GrantOperation>(operation.clone()).is_err());
    assert!(!id.is_empty());
}

#[test]
fn compare_and_set_refuses_stale_illegal_and_unproven_transitions() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    store.request(op).unwrap();

    assert!(store
        .compare_and_set(
            &id,
            GrantPhase::StoppingOld,
            GrantPhase::StartingNew,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .is_err());
    store
        .compare_and_set(
            &id,
            GrantPhase::ApprovedDesired,
            GrantPhase::StoppingOld,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .unwrap();
    assert!(store
        .compare_and_set(
            &id,
            GrantPhase::ApprovedDesired,
            GrantPhase::StoppingOld,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .is_err());
    assert!(store
        .compare_and_set(
            &id,
            GrantPhase::StoppingOld,
            GrantPhase::StartingNew,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .is_err());
}

#[test]
fn request_cannot_import_a_forged_advanced_phase_or_replacement_cessation_fact() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let mut forged = operation(&base);
    forged.phase = GrantPhase::RollingBack;
    forged.replacement_stopped = true;

    assert!(store.request(forged).is_err());
    assert_eq!(store.operations().count(), 0);
}

#[test]
fn only_matching_replacement_registration_makes_desired_policy_effective() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    let old = op.effective_policy.clone();
    let desired = op.desired_policy.clone();
    store.request(op).unwrap();
    advance_to_awaiting(&mut store, &id);

    let active = store.authorization_policy(&id).unwrap();
    assert_eq!(active.revision, old.revision);
    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Effective,
            GrantTransitionEvidence::Registered {
                generation: "wrong-generation".into(),
                revision: desired.revision.clone(),
                sandbox: ResolvedSandbox::Unrestricted,
            },
        ),
        Err(tunel_cp::grant::GrantStoreError::RegistrationMismatch)
    );
    assert_eq!(
        store.authorization_policy(&id).unwrap().revision,
        old.revision
    );
    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Effective,
            GrantTransitionEvidence::Registered {
                generation: "generation-2".into(),
                revision: desired.revision.clone(),
                sandbox: ResolvedSandbox::Unrestricted,
            },
        ),
        Ok(GrantTransitionEffect::RegisteredRunning)
    );
    assert_eq!(
        store.authorization_policy(&id).unwrap().revision,
        desired.revision
    );
    assert_eq!(
        store.get(&id).unwrap().resolution,
        Some(GrantResolution::DesiredRegistered)
    );
}

#[test]
fn unknown_replacement_stays_awaiting_and_sandbox_mismatch_selects_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    let desired = op.desired_policy.clone();
    store.request(op).unwrap();
    advance_to_awaiting(&mut store, &id);

    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Failed,
            GrantTransitionEvidence::MayHaveStartedUnknown,
        ),
        Err(tunel_cp::grant::GrantStoreError::UnresolvedReplacement)
    );
    assert_eq!(
        store.get(&id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );
    assert!(store
        .compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::Registered {
                generation: "generation-2".into(),
                revision: desired.revision,
                sandbox: ResolvedSandbox::Restricted {
                    writable_roots: vec![base.join("workspace")],
                },
            },
        )
        .is_ok());
    assert_eq!(store.get(&id).unwrap().phase, GrantPhase::RollingBack);
    assert!(store.get(&id).unwrap().resolution.is_none());
}

#[test]
fn a_different_but_covering_sandbox_registration_cannot_make_desired_effective() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    let desired_revision = op.desired_revision.clone();
    store.request(op).unwrap();
    advance_to_awaiting(&mut store, &id);
    let different_but_covering = ResolvedSandbox::Restricted {
        writable_roots: vec![base.clone()],
    };

    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Effective,
            GrantTransitionEvidence::Registered {
                generation: "generation-2".into(),
                revision: desired_revision.clone(),
                sandbox: different_but_covering.clone(),
            },
        ),
        Err(tunel_cp::grant::GrantStoreError::RegistrationMismatch)
    );
    assert_eq!(
        store.get(&id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );
    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::Registered {
                generation: "generation-2".into(),
                revision: desired_revision,
                sandbox: different_but_covering,
            },
        ),
        Ok(GrantTransitionEffect::None)
    );
    assert_eq!(store.get(&id).unwrap().phase, GrantPhase::RollingBack);
}

#[test]
fn rollback_is_not_terminal_until_replacement_cessation_and_recovery_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    let old = op.effective_policy.clone();
    store.request(op).unwrap();
    advance_to_awaiting(&mut store, &id);
    store
        .compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::HarnessConfigurationChanged,
        )
        .unwrap();

    assert!(store
        .compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::Failed,
            GrantTransitionEvidence::NoAdditionalEvidence,
        )
        .is_err());
    assert_eq!(
        store.authorization_policy(&id).unwrap().revision,
        old.revision
    );
    let rollback_registration = || GrantTransitionEvidence::RollbackRegistered {
        generation: "generation-3".into(),
        revision: old.revision.clone(),
        sandbox: ResolvedSandbox::Unrestricted,
    };
    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::Failed,
            rollback_registration(),
        ),
        Err(tunel_cp::grant::GrantStoreError::InvalidTransition)
    );
    assert_eq!(
        store.compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::ReplacementStopped,
        ),
        Ok(GrantTransitionEffect::None)
    );
    drop(store);
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    assert!(store.get(&id).unwrap().replacement_stopped);
    store
        .compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::RollbackMayHaveStarted {
                generation: "generation-3".into(),
            },
        )
        .unwrap();
    let effect = store
        .compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::Failed,
            rollback_registration(),
        )
        .unwrap();
    assert_eq!(effect, GrantTransitionEffect::RegisteredRunning);
    assert_eq!(
        store.get(&id).unwrap().resolution,
        Some(GrantResolution::RollbackRegistered)
    );
}

#[test]
fn a_may_have_started_replacement_can_end_only_after_positive_no_process_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    store.request(op).unwrap();
    advance_to_awaiting(&mut store, &id);
    store
        .compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::HarnessConfigurationChanged,
        )
        .unwrap();

    let effect = store
        .compare_and_set(
            &id,
            GrantPhase::RollingBack,
            GrantPhase::Failed,
            GrantTransitionEvidence::NoProcessesRemain,
        )
        .unwrap();
    assert_eq!(effect, GrantTransitionEffect::ConfirmedStopped);
    assert_eq!(
        store.get(&id).unwrap().resolution,
        Some(GrantResolution::ConfirmedStopped)
    );
}

#[test]
fn desired_and_effective_generations_are_never_authorized_together() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let op = operation(&base);
    let id = op.id.clone();
    store.request(op).unwrap();
    assert_eq!(store.authorized_generation(&id).unwrap(), "generation-1");
    advance_to_awaiting(&mut store, &id);
    assert_eq!(store.authorized_generation(&id).unwrap(), "generation-1");
    store
        .compare_and_set(
            &id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Effective,
            GrantTransitionEvidence::Registered {
                generation: "generation-2".into(),
                revision: store.get(&id).unwrap().desired_revision.clone(),
                sandbox: ResolvedSandbox::Unrestricted,
            },
        )
        .unwrap();
    assert_eq!(store.authorized_generation(&id).unwrap(), "generation-2");
}

#[test]
fn constrained_codex_expansion_is_typed_unsupported_before_it_becomes_desired() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let requested = temp.path().join("extra");
    let policy = policy(&workspace)
        .with_resolved_sandbox(ResolvedSandbox::Restricted {
            writable_roots: vec![workspace],
        })
        .unwrap();
    assert_eq!(
        policy.compose_expansion_for_harness(&requested, &[], proto::harness::Harness::Codex,),
        Err(tunel_cp::grant::GrantPolicyRefusal::HarnessConfigurationUnsupported)
    );
}

#[test]
fn constrained_codex_expansion_is_unsupported_even_when_existing_roots_cover_request() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let requested = temp.path().join("extra");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&requested).unwrap();
    let policy = policy(&workspace)
        .with_resolved_sandbox(ResolvedSandbox::Restricted {
            writable_roots: vec![workspace, requested.clone()],
        })
        .unwrap();

    assert_eq!(
        policy.compose_expansion_for_harness(&requested, &[], proto::harness::Harness::Codex,),
        Err(tunel_cp::grant::GrantPolicyRefusal::HarnessConfigurationUnsupported)
    );
}

#[test]
fn covering_restricted_non_codex_policy_is_not_rejected_as_a_codex_gate() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let requested = workspace.join("extra");
    fs::create_dir_all(&requested).unwrap();
    let policy = policy(&workspace)
        .with_resolved_sandbox(ResolvedSandbox::Restricted {
            writable_roots: vec![workspace],
        })
        .unwrap();

    let composed = policy
        .compose_expansion_for_harness(&requested, &[], proto::harness::Harness::ClaudeCode)
        .unwrap();
    assert!(composed
        .effective_roots()
        .is_some_and(|roots| roots.contains(&requested)));
}

#[test]
fn competing_grant_is_rejected_at_every_unresolved_phase() {
    use GrantPhase::*;
    use GrantTransitionEvidence::*;

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut store = GrantStore::open(&base.join("store")).unwrap();
    let first = operation(base);
    store.request(first.clone()).unwrap();
    register_effective(&mut store, &first.id, "generation-2");

    // Both requests extend the same valid head, so a stale generation cannot explain a refusal.
    let head = store
        .get(&first.id)
        .unwrap()
        .registered_desired_policy
        .clone()
        .unwrap();
    let extend = |path: &str, generation: &str| {
        GrantOperation::new(
            first.owner_id.clone(),
            "generation-2".into(),
            base.join(path),
            head.revision.clone(),
            head.clone(),
            vec![],
            first.owner_harness,
            generation.into(),
        )
        .unwrap()
    };
    let pending = extend("second", "generation-3");
    let competitor = extend("third", "generation-4");
    store.request(pending.clone()).unwrap();
    let check = |store: &mut GrantStore| {
        let error = store.request(competitor.clone()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unresolved write-grant operation"),
            "{error}"
        );
    };
    check(&mut store);
    for (from, to, evidence) in [
        (ApprovedDesired, StoppingOld, NoAdditionalEvidence),
        (StoppingOld, StartingNew, OldGenerationStopped),
        (StartingNew, AwaitingRegistration, ReplacementMayHaveStarted),
        (
            AwaitingRegistration,
            RollingBack,
            HarnessConfigurationChanged,
        ),
    ] {
        store
            .compare_and_set(&pending.id, from, to, evidence)
            .unwrap();
        check(&mut store);
    }
}

#[test]
fn sequential_effective_grants_extend_only_the_current_durable_head_after_reload() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let store_dir = temp.path().join("store");
    let mut store = GrantStore::open(&store_dir).unwrap();

    let first = operation(&base);
    let first_id = first.id.clone();
    store.request(first.clone()).unwrap();
    register_effective(&mut store, &first_id, "generation-2");

    let second = GrantOperation::new(
        "owner-1".into(),
        "generation-2".into(),
        base.join("extra/nested"),
        store.get(&first_id).unwrap().desired_revision.clone(),
        store
            .get(&first_id)
            .unwrap()
            .registered_desired_policy
            .clone()
            .unwrap(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-3".into(),
    )
    .unwrap();
    let second_id = second.id.clone();
    assert_eq!(
        store.request(second.clone()).unwrap(),
        GrantRequestResult::Created(second_id.clone())
    );
    register_effective(&mut store, &second_id, "generation-3");

    // An exact retry stays idempotent after later operations change the current authority
    // generation.
    assert_eq!(
        store.request(first).unwrap(),
        GrantRequestResult::Existing(first_id)
    );
    drop(store);

    let mut reloaded = GrantStore::open(&store_dir).unwrap();
    let second_output = reloaded
        .get(&second_id)
        .unwrap()
        .registered_desired_policy
        .clone()
        .unwrap();
    let third = GrantOperation::new(
        "owner-1".into(),
        "generation-3".into(),
        base.join("extra/nested/leaf"),
        second_output.revision.clone(),
        second_output,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-4".into(),
    )
    .unwrap();
    assert!(matches!(
        reloaded.request(third),
        Ok(GrantRequestResult::Created(_))
    ));
}

#[test]
fn stale_generation_revision_and_effective_policy_cannot_match_a_historical_head() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let mut store = GrantStore::open(&temp.path().join("store")).unwrap();
    let first = operation(&base);
    let first_id = first.id.clone();
    let first_policy = first.desired_policy.clone();
    store.request(first).unwrap();
    register_effective(&mut store, &first_id, "generation-2");
    let first_output = store
        .get(&first_id)
        .unwrap()
        .registered_desired_policy
        .clone()
        .unwrap();
    let second = GrantOperation::new(
        "owner-1".into(),
        "generation-2".into(),
        base.join("extra/nested"),
        first_output.revision.clone(),
        first_output,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-3".into(),
    )
    .unwrap();
    let second_id = second.id.clone();
    store.request(second).unwrap();
    register_effective(&mut store, &second_id, "generation-3");
    let current = store
        .get(&second_id)
        .unwrap()
        .registered_desired_policy
        .clone()
        .unwrap();

    // Vary only the generation to isolate that identity check.
    let stale_generation = GrantOperation::new(
        "owner-1".into(),
        "generation-2".into(),
        base.join("extra/nested/branch"),
        current.revision.clone(),
        current.clone(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-stale-out".into(),
    )
    .unwrap();
    assert!(store.request(stale_generation).is_err());

    // Vary only the bound revision to isolate that identity check.
    let mut stale_revision = GrantOperation::new(
        "owner-1".into(),
        "generation-3".into(),
        base.join("extra/nested/branch"),
        current.revision.clone(),
        current.clone(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-stale-revision".into(),
    )
    .unwrap();
    stale_revision.effective_revision = first_policy.revision.clone();
    assert!(store.request(stale_revision).is_err());

    // Vary only the sandbox mode to isolate policy equality.
    let mut alternate_policy = current.clone();
    alternate_policy.sandbox = ResolvedSandbox::Restricted {
        writable_roots: alternate_policy.effective_roots().unwrap(),
    };
    let stale_policy = GrantOperation::new(
        "owner-1".into(),
        "generation-3".into(),
        base.join("extra/nested/branch"),
        current.revision.clone(),
        alternate_policy,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-stale-policy".into(),
    )
    .unwrap();
    assert!(store.request(stale_policy).is_err());
}

#[test]
fn rollback_registration_becomes_current_head_and_supersedes_original_input() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let store_dir = temp.path().join("store");
    let mut store = GrantStore::open(&store_dir).unwrap();
    let first = operation(&base);
    let first_id = first.id.clone();
    let original_policy = first.effective_policy.clone();
    store.request(first).unwrap();
    advance_to_awaiting(&mut store, &first_id);
    store
        .compare_and_set(
            &first_id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::HarnessConfigurationChanged,
        )
        .unwrap();
    store
        .compare_and_set(
            &first_id,
            GrantPhase::RollingBack,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::ReplacementStopped,
        )
        .unwrap();
    store
        .compare_and_set(
            &first_id,
            GrantPhase::RollingBack,
            GrantPhase::RollingBack,
            GrantTransitionEvidence::RollbackMayHaveStarted {
                generation: "generation-rollback".into(),
            },
        )
        .unwrap();
    store
        .compare_and_set(
            &first_id,
            GrantPhase::RollingBack,
            GrantPhase::Failed,
            GrantTransitionEvidence::RollbackRegistered {
                generation: "generation-rollback".into(),
                revision: original_policy.revision.clone(),
                sandbox: ResolvedSandbox::Unrestricted,
            },
        )
        .unwrap();
    drop(store);

    let mut store = GrantStore::open(&store_dir).unwrap();
    // Rollback supersedes the old generation even when revision and policy remain equal.
    let stale = GrantOperation::new(
        "owner-1".into(),
        "generation-1".into(),
        base.join("extra/another"),
        original_policy.revision.clone(),
        original_policy.clone(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-stale-before-rollback".into(),
    )
    .unwrap();
    assert!(store.request(stale).is_err());

    let accepted = GrantOperation::new(
        "owner-1".into(),
        "generation-rollback".into(),
        base.join("extra"),
        original_policy.revision.clone(),
        original_policy,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-after-rollback".into(),
    )
    .unwrap();
    assert!(matches!(
        store.request(accepted),
        Ok(GrantRequestResult::Created(_))
    ));
}

#[test]
fn ambiguous_durable_authority_heads_fail_closed_instead_of_using_map_order() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("home");
    fs::create_dir_all(&base).unwrap();
    let effective = policy(&base.join("workspace"));
    let make_effective = |owner_generation: &str| {
        let mut operation = GrantOperation::new(
            "owner-1".into(),
            owner_generation.into(),
            base.join("extra"),
            effective.revision.clone(),
            effective.clone(),
            vec![],
            proto::harness::Harness::ClaudeCode,
            "generation-2".into(),
        )
        .unwrap();
        operation.phase = GrantPhase::Effective;
        operation.resolution = Some(GrantResolution::DesiredRegistered);
        operation.registered_desired_policy = Some(operation.desired_policy.clone());
        operation
    };
    let first = make_effective("generation-1");
    let second = make_effective("generation-0");
    assert_ne!(first.id, second.id);
    assert_eq!(
        first.registered_desired_policy,
        second.registered_desired_policy
    );
    let store_dir = temp.path().join("store");
    let path = GrantStore::path_under_store(&store_dir);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let history = serde_json::json!({
        "version": 2,
        "operations": {
            first.id.clone(): first.clone(),
            second.id.clone(): second.clone(),
        }
    });
    fs::write(&path, serde_json::to_vec(&history).unwrap()).unwrap();

    let mut store = GrantStore::open(&store_dir).unwrap();
    let output = first.registered_desired_policy.unwrap();
    let ambiguous = GrantOperation::new(
        "owner-1".into(),
        "generation-2".into(),
        base.join("extra/nested"),
        output.revision.clone(),
        output,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-3".into(),
    )
    .unwrap();
    assert!(store.request(ambiguous).is_err());
}

fn advance_to_awaiting(store: &mut GrantStore, id: &str) {
    for phase in [
        GrantPhase::ApprovedDesired,
        GrantPhase::StoppingOld,
        GrantPhase::StartingNew,
    ] {
        let next = phase.next().unwrap();
        let evidence = match (phase, next) {
            (GrantPhase::StoppingOld, GrantPhase::StartingNew) => {
                GrantTransitionEvidence::OldGenerationStopped
            }
            (GrantPhase::StartingNew, GrantPhase::AwaitingRegistration) => {
                GrantTransitionEvidence::ReplacementMayHaveStarted
            }
            _ => GrantTransitionEvidence::NoAdditionalEvidence,
        };
        store.compare_and_set(id, phase, next, evidence).unwrap();
    }
}

fn register_effective(store: &mut GrantStore, id: &str, generation: &str) {
    advance_to_awaiting(store, id);
    let revision = store.get(id).unwrap().desired_revision.clone();
    store
        .compare_and_set(
            id,
            GrantPhase::AwaitingRegistration,
            GrantPhase::Effective,
            GrantTransitionEvidence::Registered {
                generation: generation.into(),
                revision,
                sandbox: ResolvedSandbox::Unrestricted,
            },
        )
        .unwrap();
}

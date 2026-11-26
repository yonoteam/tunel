use proto::harness::Harness;
use proto::payload::{Activity, FinishedChildrenRequest, ResidentCapabilities, ResidentOrigin};
use tunel_cp::launcher::{validate_unit_name, Liveness};
use tunel_cp::lifecycle::{Event, MarkKind};
use tunel_cp::registry::{
    model_id_with_suffix, normalize_resident_name, NameError, Registry, ResidentRecord,
    ResidentState, MARKS_OWED_CAP,
};

/// The helper uses a fixed old `state_since` so a fresh timestamp must differ.
/// Two `now_ms()` calls in one millisecond could conceal a missing state stamp.
fn record(model_id: &str, state: ResidentState) -> ResidentRecord {
    ResidentRecord {
        model_id: model_id.to_string(),
        unit: format!("resident-{model_id}.service"),
        dir: std::path::PathBuf::from(format!("/nonexistent/{model_id}")),
        mandate_path: std::path::PathBuf::from(format!(
            "/nonexistent/{model_id}/agents/mandate.md"
        )),
        session_id: Some(format!("sess-{model_id}")),
        state,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 0,
        state_since: 1,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: String::new(),
        parent_id: None,
        origin: ResidentOrigin::Operator,
        capabilities: ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    }
}

fn rec(model_id: &str) -> ResidentRecord {
    ResidentRecord {
        model_id: model_id.to_string(),
        unit: format!("resident-{model_id}.service"),
        dir: std::path::PathBuf::from("/tmp/proj"),
        mandate_path: std::path::PathBuf::from("/tmp/proj/agents/mandate.md"),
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
        harness: Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: String::new(),
        parent_id: None,
        origin: ResidentOrigin::Operator,
        capabilities: ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    }
}

fn finished_record(
    id: &str,
    parent: Option<&str>,
    state: Option<proto::payload::NativeState>,
) -> ResidentRecord {
    let mut r = record(id, ResidentState::Stopped);
    r.name = id.into();
    r.parent_id = parent.map(str::to_owned);
    if parent.is_some() {
        r.origin = ResidentOrigin::Native;
        r.execution.kind = proto::payload::ExecutionKind::Native;
        r.execution.execution_owner_id = "owner".into();
        r.execution.authority_owner_id = "owner".into();
        r.execution.native_state = state;
    }
    r
}

fn finished_map(reg: &Registry) -> serde_json::Value {
    serde_json::to_value(reg.models_body()).unwrap()
}

fn finished_row<'a>(map: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    map["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
}

fn listed_rows(reg: &Registry, parent: &str) -> Vec<proto::payload::ModelRow> {
    tunel_cp::finished_children::answer(
        &tunel_cp::testing::finished_children_rows(reg),
        FinishedChildrenRequest::List {
            model_id: parent.into(),
            nonce: "test".into(),
            after: None,
        },
    )
    .rows
    .unwrap()
    .into_iter()
    .map(|row| row.row)
    .collect()
}

fn finished_tree(reg: &mut Registry) {
    use proto::payload::NativeState::*;
    for r in [
        finished_record("owner", None, None),
        finished_record("child", Some("owner"), Some(Completed)),
        finished_record("failed", Some("owner"), Some(Failed)),
        finished_record("grandchild", Some("child"), Some(Failed)),
    ] {
        reg.insert(r).unwrap();
    }
}

#[test]
fn finished_native_children_are_not_in_the_map() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    finished_tree(&mut reg);

    let ids: Vec<_> = reg
        .models_body()
        .models
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(
        ids,
        ["owner"],
        "only the independent resident remains in the map"
    );
}

#[test]
fn map_projection_reuses_the_annotation_hidden_flags() {
    let source = include_str!("../src/registry.rs");
    let map = source
        .split("pub fn models_body(&self) -> Activity {")
        .nth(1)
        .and_then(|rest| rest.split("pub(crate) fn finished_children_rows").next())
        .expect("models_body projection seam");
    assert!(map.contains("full_models_projection"));
    assert!(
        !map.contains("hidden_flags"),
        "map projection walked the descendant tree again"
    );

    let full = source
        .split("fn full_models_projection(&self) -> (Activity, Vec<bool>) {")
        .nth(1)
        .and_then(|rest| rest.split("fn top_level").next())
        .expect("full projection seam");
    assert_eq!(full.matches("annotate_with_hidden").count(), 1);
}

#[test]
fn map_bytes_on_the_166_row_registry_shape() {
    use proto::payload::NativeState::*;
    use proto::payload::ServerPayload as _;

    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    for owner_at in 0..8 {
        let owner = format!("owner-{owner_at}");
        reg.insert(finished_record(&owner, None, None)).unwrap();
        let count = if owner_at < 6 { 20 } else { 19 };
        for child_at in 0..count {
            let id = format!("child-{owner_at}-{child_at:03}");
            let state = if owner_at == 0 && child_at < 6 {
                Failed
            } else {
                Completed
            };
            reg.insert(finished_record(&id, Some(&owner), Some(state)))
                .unwrap();
        }
    }

    let all_rows = tunel_cp::testing::finished_children_rows(&reg);
    assert_eq!(all_rows.len(), 166);
    let before_body = Activity {
        warnings: Vec::new(),
        models: all_rows,
    }
    .to_body();
    let before_bytes = serde_json::to_vec(&before_body).unwrap().len();
    let body = reg.models_body().to_body();
    let rows = body["models"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        8,
        "158 hideable native children leave the 166-row map"
    );
    assert_eq!(
        rows.iter()
            .map(|row| row["finished_children"].as_u64().unwrap_or(0))
            .sum::<u64>(),
        158
    );
    assert_eq!(
        rows.iter()
            .map(|row| row["failed_children"].as_u64().unwrap_or(0))
            .sum::<u64>(),
        6
    );
    let after_bytes = serde_json::to_vec(&body).unwrap().len();
    assert!(after_bytes < before_bytes);
    eprintln!("166-row registry body: before={before_bytes} bytes after={after_bytes} bytes");
}

#[test]
fn counts_are_direct_and_failed_is_a_subset() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    finished_tree(&mut reg);
    let map = finished_map(&reg);
    assert_eq!(map["models"].as_array().unwrap().len(), 1);
    let owner = finished_row(&map, "owner");
    assert_eq!(owner["finished_children"], 2);
    assert_eq!(owner["failed_children"], 1);
    let children = listed_rows(&reg, "owner");
    assert_eq!(
        children
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["child", "failed"]
    );
    let child = children.iter().find(|row| row.id == "child").unwrap();
    assert_eq!(child.finished_children, 1);
    assert_eq!(child.failed_children, 1);
    assert!(child.finished_generation.is_none());
    assert_eq!(listed_rows(&reg, "child")[0].id, "grandchild");
}

fn non_hideable_grandchild(state: Option<proto::payload::NativeState>) {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    reg.insert(finished_record("owner", None, None)).unwrap();
    reg.insert(finished_record(
        "child",
        Some("owner"),
        Some(proto::payload::NativeState::Completed),
    ))
    .unwrap();
    reg.insert(finished_record("grandchild", Some("child"), state))
        .unwrap();
    let map = finished_map(&reg);
    let owner = finished_row(&map, "owner");
    assert!(owner.get("finished_children").is_none());
    assert!(owner.get("finished_generation").is_none());
    // Remove the blocking descendant to prove the projection computes
    // finished metadata when the subtree qualifies.
    reg.remove("grandchild").unwrap();
    assert_eq!(
        finished_row(&finished_map(&reg), "owner")["finished_children"],
        1
    );
}

#[test]
fn a_finished_child_with_a_running_grandchild_would_stay() {
    non_hideable_grandchild(Some(proto::payload::NativeState::Running));
}

#[test]
fn a_finished_child_with_an_unknown_grandchild_would_stay() {
    non_hideable_grandchild(Some(proto::payload::NativeState::Unknown));
    non_hideable_grandchild(None);
}

#[test]
fn detached_and_unknown_are_never_hidden() {
    use proto::payload::NativeState::*;
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    reg.insert(finished_record("owner", None, None)).unwrap();
    for (id, state) in [
        ("detached", Detached),
        ("unknown", Unknown),
        ("discovered", Discovered),
        ("running", Running),
        ("cancelling", Cancelling),
        ("completed", Completed),
        ("failed", Failed),
        ("cancelled", Cancelled),
    ] {
        reg.insert(finished_record(id, Some("owner"), Some(state)))
            .unwrap();
    }
    let mut independent = finished_record("independent", Some("owner"), Some(Completed));
    independent.execution.kind = proto::payload::ExecutionKind::Independent;
    independent.origin = ResidentOrigin::TunelSpawned;
    reg.insert(independent).unwrap();
    let map = finished_map(&reg);
    assert_eq!(finished_row(&map, "owner")["finished_children"], 3);
    assert_eq!(finished_row(&map, "owner")["failed_children"], 1);
    assert!(finished_row(&map, "independent")
        .get("finished_generation")
        .is_none());
}

#[test]
fn finished_generation_changes_when_a_hidden_grandchild_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    finished_tree(&mut reg);
    let before = finished_row(&finished_map(&reg), "owner")["finished_generation"].clone();
    reg.remove("grandchild").unwrap();
    assert_ne!(
        before,
        finished_row(&finished_map(&reg), "owner")["finished_generation"]
    );
    reg.remove("child").unwrap();
    reg.remove("failed").unwrap();
    assert!(finished_row(&finished_map(&reg), "owner")
        .get("finished_generation")
        .is_none());
}

#[test]
fn finished_generation_changes_when_a_hidden_childs_state_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    finished_tree(&mut reg);
    let before = finished_row(&finished_map(&reg), "owner")["finished_generation"].clone();
    let mut child = reg.get("child").unwrap().clone();
    child.execution.native_state = Some(proto::payload::NativeState::Failed);
    reg.insert(child.clone()).unwrap();
    let changed = finished_row(&finished_map(&reg), "owner")["finished_generation"].clone();
    assert_ne!(before, changed);
    child.execution.native_generation += 1;
    reg.insert(child).unwrap();
    assert_ne!(
        changed,
        finished_row(&finished_map(&reg), "owner")["finished_generation"]
    );
}

#[test]
fn finished_generation_is_stable_across_reload() {
    const REGISTRY: &str = "TUNEL_TEST_FINISHED_REGISTRY";
    const EXPECTED: &str = "TUNEL_TEST_FINISHED_EXPECTED";
    if let Some(path) = std::env::var_os(REGISTRY) {
        let reg = Registry::load_or_create(std::path::Path::new(&path)).unwrap();
        assert_eq!(
            finished_row(&finished_map(&reg), "owner")["finished_generation"],
            std::env::var(EXPECTED).unwrap()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    finished_tree(&mut reg);
    let before = finished_row(&finished_map(&reg), "owner")["finished_generation"].clone();
    assert!(before.is_string());
    drop(reg);
    let reg = Registry::load_or_create(&path).unwrap();
    assert_eq!(
        before,
        finished_row(&finished_map(&reg), "owner")["finished_generation"]
    );
    drop(reg);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "finished_generation_is_stable_across_reload",
            "--nocapture",
        ])
        .env(REGISTRY, &path)
        .env(EXPECTED, before.as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fresh process: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn finished_generation_matches_the_shared_vector() {
    let vector: serde_json::Value = serde_json::from_str(include_str!(
        "../../proto/tests/fixtures/finished-generation.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    reg.insert(finished_record("owner", None, None)).unwrap();
    for row in vector["rows"].as_array().unwrap() {
        let mut r = finished_record(
            row["id"].as_str().unwrap(),
            row["parent_id"].as_str(),
            Some(serde_json::from_value(row["native_state"].clone()).unwrap()),
        );
        r.execution.native_generation = row["native_generation"].as_u64().unwrap();
        reg.insert(r).unwrap();
    }
    assert_eq!(
        finished_row(&finished_map(&reg), "owner")["finished_generation"],
        vector["finished_generation"]
    );
    let mut rows = tunel_cp::testing::finished_children_rows(&reg);
    rows.reverse();
    tunel_cp::native::finished::annotate(&mut rows);
    assert_eq!(
        rows.iter()
            .find(|row| row.id == "owner")
            .unwrap()
            .finished_generation
            .as_deref(),
        vector["finished_generation"].as_str()
    );
}

#[test]
fn resident_name_normalization_trims_unicode_whitespace_and_counts_scalars() {
    let normalized = normalize_resident_name("\u{2003}  Alpha  \u{3000}").unwrap();
    assert_eq!(normalized.as_str(), "Alpha");
    assert!(matches!(
        normalize_resident_name(" \t\n "),
        Err(NameError::Empty)
    ));
    let too_long = "é".repeat(proto::action::MAX_RESIDENT_NAME_CHARS + 1);
    assert!(matches!(
        normalize_resident_name(&too_long),
        Err(NameError::TooLong { .. })
    ));
    assert!(normalize_resident_name(&"é".repeat(proto::action::MAX_RESIDENT_NAME_CHARS)).is_ok());
}

#[test]
fn harness_spoke_does_not_promote_a_generation_with_a_matching_hard_stop_intent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    let owner_id = "intent-owner";
    registry
        .insert(record(owner_id, ResidentState::Starting))
        .unwrap();
    let before = registry.get(owner_id).unwrap().clone();
    let intent = registry
        .prepare_owner_hard_stop_intent(owner_id, before.state, before.state_since)
        .unwrap();

    let promoted = registry.apply(owner_id, &Event::HarnessSpoke).unwrap();

    assert_eq!(
        promoted, None,
        "promotion is deferred while Stop owns this generation"
    );
    let after = registry.get(owner_id).unwrap();
    assert_eq!(after.state, ResidentState::Starting);
    assert_eq!(after.state_since, before.state_since);
    assert_eq!(
        after.execution.owner_hard_stop_intent.as_ref(),
        Some(&intent)
    );
}

#[test]
fn named_reservations_are_exact_case_and_globally_unique() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let a = std::path::Path::new("/projects/a");
    let b = std::path::Path::new("/projects/b");
    let caps = ResidentCapabilities {
        coordinator: true,
        can_spawn: false,
    };
    let make = |id: &str, at: &std::path::Path| {
        let mut r = rec(id);
        r.dir = at.to_path_buf();
        r
    };

    let upper = reg
        .reserve_named(a, " Alpha ", None, ResidentOrigin::Operator, caps, |id| {
            make(id, a)
        })
        .unwrap();
    let lower = reg
        .reserve_named(b, "alpha", None, ResidentOrigin::Operator, caps, |id| {
            make(id, b)
        })
        .unwrap();
    assert_ne!(upper, lower);
    let err = reg
        .reserve_named(b, "Alpha", None, ResidentOrigin::Operator, caps, |id| {
            make(id, b)
        })
        .expect_err("trimmed duplicate names must be rejected globally");
    assert!(
        err.to_string().contains(&upper),
        "existing holder should be named: {err}"
    );
    assert_eq!(reg.list().len(), 2);
    assert_eq!(reg.children_of(&upper).count(), 0);
    let invalid_parent = reg
        .reserve_named(
            b,
            "Orphan",
            Some("missing-parent"),
            ResidentOrigin::TunelSpawned,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| make(id, b),
        )
        .expect_err("a child cannot be reserved under an unknown resident");
    assert!(invalid_parent.to_string().contains("missing-parent"));
    assert_eq!(
        reg.list().len(),
        2,
        "ancestry refusal leaves no reservation"
    );
}

#[test]
fn a_found_origin_is_never_registered() {
    // Found processes must have no registry record from which controls could
    // be granted. Check the reservation error, file bytes and record count.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let at = std::path::Path::new("/projects/a");
    let caps = ResidentCapabilities {
        coordinator: false,
        can_spawn: false,
    };
    let owner = reg
        .reserve_named(at, "owner", None, ResidentOrigin::Operator, caps, |id| {
            rec(id)
        })
        .unwrap();
    let before = std::fs::read(&path).unwrap();

    for parent in [None, Some(owner.as_str())] {
        let err = reg
            .reserve_named(at, "found", parent, ResidentOrigin::Found, caps, |id| {
                rec(id)
            })
            .expect_err("a found process must never become a registry record");
        assert!(
            err.to_string().contains("never registered"),
            "unexpected refusal: {err}"
        );
    }
    assert_eq!(reg.list().len(), 1);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused found reservation wrote to the registry"
    );
    // Release the registry's lifetime file lock before reopening it.
    drop(reg);
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert_eq!(reloaded.list().len(), 1);
}

#[test]
fn identity_ancestry_and_capabilities_survive_reload_and_lifecycle_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let root_dir = std::path::Path::new("/workspace/root");
    let child_dir = std::path::Path::new("/workspace/root/sub");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let caps = ResidentCapabilities {
        coordinator: true,
        can_spawn: true,
    };
    let root = reg
        .reserve_named(
            root_dir,
            "Coordinator",
            None,
            ResidentOrigin::Operator,
            caps,
            |id| {
                let mut r = rec(id);
                r.dir = root_dir.to_path_buf();
                r
            },
        )
        .unwrap();
    let child = reg
        .reserve_named(
            child_dir,
            "Worker",
            Some(&root),
            ResidentOrigin::TunelSpawned,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = child_dir.to_path_buf();
                r
            },
        )
        .unwrap();
    assert_eq!(
        reg.children_of(&root)
            .map(|r| r.model_id.as_str())
            .collect::<Vec<_>>(),
        vec![child.as_str()]
    );
    assert!(reg.has_children(&root));
    reg.apply(&child, &Event::HarnessSpoke).unwrap();
    drop(reg);

    let reg = Registry::load_or_create(&path).unwrap();
    let root_row = reg.get(&root).unwrap();
    let child_row = reg.get(&child).unwrap();
    assert_eq!(root_row.name, "Coordinator");
    assert_eq!(root_row.origin, ResidentOrigin::Operator);
    assert_eq!(
        root_row.capabilities,
        ResidentCapabilities {
            coordinator: caps.coordinator,
            can_spawn: false,
        }
    );
    assert_eq!(child_row.parent_id.as_deref(), Some(root.as_str()));
    assert_eq!(child_row.origin, ResidentOrigin::TunelSpawned);
    assert_eq!(
        child_row.capabilities,
        ResidentCapabilities {
            coordinator: false,
            can_spawn: false
        }
    );
    assert_eq!(child_row.state, ResidentState::Running);
}

#[test]
fn legacy_name_migration_is_stable_and_resolves_collisions_without_refusing_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut alpha = rec("alpha-1111");
    alpha.dir = std::path::PathBuf::from("/one/shared");
    let mut beta = rec("beta-2222");
    beta.dir = std::path::PathBuf::from("/two/shared");
    let mut legacy = std::collections::BTreeMap::new();
    legacy.insert(alpha.model_id.clone(), alpha);
    legacy.insert(beta.model_id.clone(), beta);
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let first =
        Registry::load_or_create(&path).expect("legacy collision must not refuse the registry");
    let names: Vec<_> = first.list().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(names.iter().all(|name| name.starts_with("shared")));
    assert!(first.list().iter().all(|r| r.parent_id.is_none()
        && r.origin == ResidentOrigin::Operator
        && r.capabilities
            == ResidentCapabilities {
                coordinator: false,
                can_spawn: false
            }));
    let snapshot: std::collections::BTreeMap<_, _> = first
        .list()
        .iter()
        .map(|r| (r.model_id.clone(), r.name.clone()))
        .collect();
    drop(first);
    let second = Registry::load_or_create(&path).unwrap();
    assert_eq!(
        second
            .list()
            .iter()
            .map(|r| (r.model_id.clone(), r.name.clone()))
            .collect::<std::collections::BTreeMap<_, _>>(),
        snapshot
    );
}

#[test]
fn activity_projection_uses_canonical_workspace_and_ancestry_not_directory_labels() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("one").join("shared");
    let b = dir.path().join("two").join("shared");
    let c = dir.path().join("elsewhere").join("one").join("shared");
    let a_child = a.join("nested");
    std::fs::create_dir_all(&a_child).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::create_dir_all(&c).unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let root = reg
        .reserve_named(
            &a,
            "A",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = a.clone();
                r
            },
        )
        .unwrap();
    let sibling = reg
        .reserve_named(
            &a,
            "B",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = a.clone();
                r
            },
        )
        .unwrap();
    let other = reg
        .reserve_named(
            &b,
            "C",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = b.clone();
                r
            },
        )
        .unwrap();
    let same_hint = reg
        .reserve_named(
            &c,
            "E",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = c.clone();
                r
            },
        )
        .unwrap();
    let child = reg
        .reserve_named(
            &a_child,
            "D",
            Some(&root),
            ResidentOrigin::TunelSpawned,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = a_child.clone();
                r
            },
        )
        .unwrap();
    let body = reg.models_body();
    let row = |id: &str| body.models.iter().find(|r| r.id == id).unwrap();
    let canonical_a = a.canonicalize().unwrap();
    let mut digest = Sha256::new();
    digest.update(canonical_a.as_os_str().as_encoded_bytes());
    let expected = format!("ws-{}", &hex::encode(digest.finalize())[..24]);
    assert_eq!(row(&root).workspace_id.as_deref(), Some(expected.as_str()));
    assert_eq!(row(&root).workspace_id, row(&sibling).workspace_id);
    assert_eq!(
        row(&root).workspace_label.as_deref(),
        Some(format!("one/shared · {}", &expected[3..7]).as_str())
    );
    assert_ne!(row(&other).workspace_id, row(&root).workspace_id);
    assert_eq!(row(&other).workspace_label.as_deref(), Some("two/shared"));
    let other_id = row(&same_hint).workspace_id.as_deref().unwrap();
    assert_eq!(
        row(&same_hint).workspace_label.as_deref(),
        Some(format!("one/shared · {}", &other_id[3..7]).as_str())
    );
    assert_ne!(row(&same_hint).workspace_label, row(&root).workspace_label);
    assert_eq!(row(&child).workspace_id, row(&root).workspace_id);
    assert_eq!(row(&child).workspace_label, row(&root).workspace_label);
    assert_eq!(row(&child).parent_id.as_deref(), Some(root.as_str()));
    assert_eq!(row(&child).dir, a_child.to_string_lossy());
}

#[test]
fn workspace_aliases_keep_one_id_after_the_shared_directory_disappears() {
    use std::os::unix::fs::symlink;

    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let alias = scratch.path().join("alias");
    symlink(&workspace, &alias).unwrap();

    let registry_path = scratch.path().join("registry.json");
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    let first = registry
        .reserve_named(
            &workspace,
            "First",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = workspace.clone();
                r
            },
        )
        .unwrap();
    let second = registry
        .reserve_named(
            &alias,
            "Second",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = alias.clone();
                r
            },
        )
        .unwrap();

    let before = registry.models_body();
    let workspace_id = before
        .models
        .iter()
        .find(|r| r.id == first)
        .unwrap()
        .workspace_id
        .clone();
    assert_eq!(
        before
            .models
            .iter()
            .find(|r| r.id == second)
            .unwrap()
            .workspace_id,
        workspace_id
    );
    std::fs::remove_dir(&workspace).unwrap();

    let after = registry.models_body();
    assert_eq!(
        after
            .models
            .iter()
            .find(|r| r.id == first)
            .unwrap()
            .workspace_id,
        workspace_id
    );
    assert_eq!(
        after
            .models
            .iter()
            .find(|r| r.id == second)
            .unwrap()
            .workspace_id,
        workspace_id,
        "canonical and symlink aliases must remain one workspace after deletion"
    );
}

#[test]
fn a_canonical_workspace_id_is_stable_after_its_directory_disappears() {
    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let registry_path = scratch.path().join("registry.json");
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    let id = registry
        .reserve_named(
            &workspace,
            "Resident",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            |id| {
                let mut r = rec(id);
                r.dir = workspace.clone();
                r
            },
        )
        .unwrap();
    let before = registry
        .models_body()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .unwrap()
        .workspace_id;
    std::fs::remove_dir(&workspace).unwrap();
    let after = registry
        .models_body()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .unwrap()
        .workspace_id;
    assert_eq!(after, before);
}

#[test]
fn workspace_resolution_applies_parent_after_resolving_a_symlink() {
    use std::os::unix::fs::symlink;

    let scratch = tempfile::tempdir().unwrap();
    let real = scratch.path().join("real");
    let target = real.join("base");
    std::fs::create_dir_all(&target).unwrap();
    let alias = scratch.path().join("alias");
    symlink(&target, &alias).unwrap();
    let through_alias = alias.join("..").join("child");
    let direct = real.join("child");
    assert_eq!(
        through_alias.canonicalize().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        through_alias.parent().unwrap().canonicalize().unwrap(),
        real.canonicalize().unwrap(),
        "the fixture must resolve the symlink before applying `..`"
    );

    let mut registry = Registry::load_or_create(&scratch.path().join("registry.json")).unwrap();
    let reserve = |registry: &mut Registry, dir: &std::path::Path, name: &str| {
        registry
            .reserve_named(
                dir,
                name,
                None,
                ResidentOrigin::Operator,
                ResidentCapabilities {
                    coordinator: false,
                    can_spawn: false,
                },
                |id| {
                    let mut r = rec(id);
                    r.dir = dir.to_path_buf();
                    r
                },
            )
            .unwrap()
    };
    let aliased_id = reserve(&mut registry, &through_alias, "Aliased");
    let direct_id = reserve(&mut registry, &direct, "Direct");
    let rows = registry.models_body();
    let aliased = rows.models.iter().find(|r| r.id == aliased_id).unwrap();
    let direct_row = rows.models.iter().find(|r| r.id == direct_id).unwrap();
    assert_eq!(aliased.workspace_id, direct_row.workspace_id);
    assert_eq!(aliased.dir, direct_row.dir);
}

/// Reservation assigns distinct suffixes to residents sharing a directory,
/// as tested in `tests/model_id.rs`. This function only constructs the id.
#[test]
fn model_id_is_derived_from_the_directory() {
    let a = model_id_with_suffix(
        std::path::Path::new("/home/x/Programs/tunel"),
        &[0xa1, 0xb2],
    );
    let b = model_id_with_suffix(
        std::path::Path::new("/home/x/Programs/tunel"),
        &[0xc3, 0xd4],
    );
    assert_eq!(a, "tunel-a1b2", "should carry the dirname: {a}");
    assert_ne!(a, b, "the suffix is what distinguishes them");
}

#[test]
fn an_ordinary_directory_name_still_yields_a_usable_unit_name() {
    // Resident ids become unit names. Spaces must remain launchable, and
    // glob characters must not match other resident units.
    for dir in ["/home/x/My Project", "/home/x/web*", "/home/x/++"] {
        let id = model_id_with_suffix(std::path::Path::new(dir), &[0x01, 0x02, 0x03, 0x04, 0x05]);
        let unit = format!("resident-{id}.service");
        assert!(validate_unit_name(&unit).is_ok(), "{dir} gave {unit}");
    }

    let spaced = model_id_with_suffix(std::path::Path::new("/home/x/My Project"), &[0xff]);
    assert_eq!(spaced, "My-Project-ff", "{spaced}");
}

#[test]
fn records_survive_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.insert(rec("proj-aaaa")).unwrap();
        reg.set_session_id("proj-aaaa", "sess-1").unwrap();
        reg.apply("proj-aaaa", &Event::HarnessSpoke).unwrap();
    }
    let reg = Registry::load_or_create(&path).unwrap();
    let got = reg.get("proj-aaaa").expect("record survived");
    assert_eq!(got.state, ResidentState::Running);
    assert_eq!(got.session_id.as_deref(), Some("sess-1"));
}

/// A ceiling kill closes the shim connection and can set `Stopped` before
/// the sweep obtains the cause from the manager. Add the later reason without
/// changing `state_since`, which concurrent probes use as a generation check,
/// or queuing another stop mark for the conversation.
#[test]
fn a_stop_that_was_a_ceiling_kill_gains_the_reason_without_ending_twice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    reg.insert(record("proj-aaaa", ResidentState::Running))
        .unwrap();

    reg.apply(
        "proj-aaaa",
        &Event::ShimLost {
            liveness: Liveness::Gone,
        },
    )
    .unwrap();
    let stopped = reg.get("proj-aaaa").unwrap().clone();
    assert_eq!(stopped.state, ResidentState::Stopped);
    assert_eq!(
        stopped.reason, None,
        "the connection closing cannot know why, and must not invent one"
    );
    let marks_after_stop = stopped.marks_owed.len();

    reg.apply("proj-aaaa", &Event::KilledAtLimit).unwrap();
    let explained = reg.get("proj-aaaa").unwrap();
    assert_eq!(
        explained.reason.as_deref(),
        Some("stopped at a memory limit"),
        "a resident stopped at its wall was left with no account of it"
    );
    assert_eq!(explained.state, ResidentState::Stopped);
    assert_eq!(
        explained.state_since, stopped.state_since,
        "explaining an ending restamped it, invalidating every concurrent probe"
    );
    assert_eq!(
        explained.marks_owed.len(),
        marks_after_stop,
        "explaining an ending queued a second one for the conversation"
    );

    // Repeating the explanation must not rewrite the registry on every sweep.
    let before = reg.get("proj-aaaa").unwrap().clone();
    assert!(
        reg.apply("proj-aaaa", &Event::KilledAtLimit)
            .unwrap()
            .is_none(),
        "an explanation already on the record was written a second time"
    );
    assert_eq!(reg.get("proj-aaaa").unwrap().reason, before.reason);
}

#[test]
fn state_and_trace_updates_apply_to_the_named_record_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    reg.insert(rec("a-1111")).unwrap();
    reg.insert(rec("b-2222")).unwrap();
    reg.apply("a-1111", &Event::HarnessSpoke).unwrap();
    reg.touch_trace("a-1111", 4242).unwrap();
    assert_eq!(reg.get("a-1111").unwrap().state, ResidentState::Running);
    assert_eq!(reg.get("a-1111").unwrap().last_trace_ts, 4242);
    assert_eq!(reg.get("b-2222").unwrap().state, ResidentState::Starting);
    assert_eq!(reg.get("b-2222").unwrap().last_trace_ts, 0);
}

#[test]
fn updating_an_unknown_model_is_an_error_not_a_silent_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    assert!(reg.apply("ghost-0000", &Event::HarnessSpoke).is_err());
}

#[test]
fn two_concurrent_writers_both_survive_and_the_file_still_parses() {
    // Independent opens acquire separate file descriptions, so `flock`
    // excludes these threads as it excludes daemon and CLI processes.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.insert(rec("a-1111")).unwrap();
        reg.insert(rec("b-2222")).unwrap();
    }

    const ROUNDS: u64 = 60;
    let writers: Vec<_> = ["a-1111", "b-2222"]
        .into_iter()
        .map(|id| {
            let path = path.clone();
            std::thread::spawn(move || {
                for i in 1..=ROUNDS {
                    let mut reg = Registry::load_or_create(&path).expect("registry still parses");
                    reg.touch_trace(id, i).unwrap();
                    // Alternate event inputs. The preceding trace update ensures
                    // every iteration saves even when the event returns `Stay`.
                    reg.apply(
                        id,
                        if i % 2 == 0 {
                            &Event::HarnessSpoke
                        } else {
                            &Event::HandoffDeclared
                        },
                    )
                    .unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }

    // Whole-file saves must preserve both records and their unit names,
    // which are required to stop residents.
    let reg = Registry::load_or_create(&path).expect("the registry still parses");
    for id in ["a-1111", "b-2222"] {
        let got = reg.get(id).unwrap_or_else(|| panic!("{id} was lost"));
        assert_eq!(got.last_trace_ts, ROUNDS, "{id} lost an update");
        assert_eq!(got.unit, format!("resident-{id}.service"));
    }

    let leftovers: Vec<_> = dir
        .path()
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
}

#[test]
fn the_registry_is_readable_only_by_its_owner() {
    // The registry contains project paths, mandate paths and session ids.
    // Its owner-only mode complements the 0700 store and 0600 adapter socket.
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    reg.insert(rec("proj-aaaa")).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "registry.json is {mode:o}");
}

/// Constructing `Activity` makes missing or misspelled required fields a
/// compile error. Check the full wire body too: omit an absent `reason`,
/// and leave `pending_approvals` for the caller to add.
#[test]
fn the_activity_map_is_built_from_the_type_the_phone_parses() {
    use proto::payload::ServerPayload as _;

    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let mut r = rec("proj-aaaa");
    r.dir = std::path::PathBuf::from("/srv/work/a");
    r.created_at = 1_699_000_000_000;
    reg.insert(r).unwrap();
    reg.apply("proj-aaaa", &Event::HarnessSpoke).unwrap();
    reg.touch_trace("proj-aaaa", 1_700_000_000_000).unwrap();

    let map: proto::payload::Activity = reg.models_body();
    assert_eq!(map.models.len(), 1);
    assert_eq!(map.models[0].id, "proj-aaaa");
    assert_eq!(map.models[0].pending_approvals, None);
    assert_eq!(
        map.to_body(),
        serde_json::json!({ "models": [{
            "id": "proj-aaaa",
            "state": "running",
            "last_activity": 1_700_000_000_000u64,
            "dir": "/srv/work/a",
            "created_at": 1_699_000_000_000u64,
            "name": "a",
            "workspace_id": "ws-66299fefa08865f30a5c637a",
            "workspace_label": "a",
            "origin": "operator",
            "capabilities": { "coordinator": false, "can_spawn": false },
            "execution_kind": "independent",
            "execution_owner_id": "proj-aaaa",
            "authority_owner_id": "proj-aaaa",
        }]}),
        "the activity map on the wire is not what it was before it had a type"
    );
}

#[test]
fn models_body_matches_the_shape_the_pwa_renders() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    reg.insert(rec("proj-aaaa")).unwrap();
    reg.apply("proj-aaaa", &Event::HarnessSpoke).unwrap();
    reg.touch_trace("proj-aaaa", 99).unwrap();

    let models = reg.models_body().models;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "proj-aaaa");
    assert_eq!(models[0].state, "running");
    assert_eq!(models[0].last_activity, 99);
}

/// The activity map includes the directory so the operator can locate a
/// resident's work without inferring it from the resident id.
#[test]
fn the_activity_map_names_the_directory_and_when_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let mut r = rec("proj-aaaa");
    r.dir = std::path::PathBuf::from("/home/op/Programs/my_projects/tunel");
    r.created_at = 1_700_000_000_000;
    reg.insert(r).unwrap();

    let models = reg.models_body().models;
    assert_eq!(models[0].dir, "/home/op/Programs/my_projects/tunel");
    assert_eq!(models[0].created_at, 1_700_000_000_000);
}

/// Deployed registry files may omit fields added by newer builds.
#[test]
fn a_registry_written_before_this_field_existed_still_loads() {
    // A parse failure would prevent access to unit names needed for Stop.
    // Default records predating harness selection to Claude Code.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::write(
        &path,
        r#"{"tunel-abcd":{
            "model_id":"tunel-abcd","unit":"resident-tunel-abcd.service",
            "dir":"/srv/p","mandate_path":"/srv/p/agents/mandate.md",
            "session_id":null,"state":"stopped",
            "last_trace_ts":0,"disk_bytes":0}}"#,
    )
    .unwrap();

    let registry = Registry::load_or_create(&path).expect("an old registry still loads");
    let rec = registry.get("tunel-abcd").expect("tunel-abcd");
    assert_eq!(rec.harness, Harness::ClaudeCode);
}

/// The activity map supplies the harness badge displayed by the app.
#[test]
fn the_activity_map_says_which_harness_each_row_is() {
    use proto::payload::ServerPayload as _;

    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let mut r = rec("proj-aaaa");
    r.harness = Harness::Codex;
    reg.insert(r).unwrap();

    let map = reg.models_body();
    assert_eq!(map.models[0].harness, Harness::Codex);
    // The default harness is omitted on the wire. A non-default harness
    // must serialize explicitly for the app to display its badge.
    let body = map.to_body();
    assert_eq!(body["models"][0]["harness"], "codex");
}

#[test]
fn removing_a_record_takes_it_out_of_the_map_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    {
        let mut r = Registry::load_or_create(&path).unwrap();
        r.insert(rec("m1")).unwrap();
        r.insert(rec("m2")).unwrap();
        assert!(r.remove("m1").unwrap());
        assert!(!r.remove("m1").unwrap());
    }
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert!(reloaded.get("m1").is_none());
    assert!(
        reloaded.get("m2").is_some(),
        "removing one must not disturb another"
    );
}

/// Send stop reasons in the activity map so the app can explain an
/// unrequested stop rather than showing only `stopped`.
#[test]
fn a_reason_rides_the_activity_map_beside_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    reg.insert(rec("proj-aaaa")).unwrap();
    reg.insert(rec("proj-bbbb")).unwrap();
    // Derive the failed-start reason from the lifecycle table, rather
    // than supplying it in the fixture.
    reg.apply(
        "proj-aaaa",
        &Event::StartupDeadlinePassed {
            liveness: Liveness::Gone,
        },
    )
    .unwrap();
    reg.apply("proj-bbbb", &Event::HarnessSpoke).unwrap();

    use proto::payload::ServerPayload as _;

    let map = reg.models_body();
    let with = map.models.iter().find(|m| m.id == "proj-aaaa").unwrap();
    assert_eq!(with.reason.as_deref(), Some("Never started"));

    // Assert the serialized absence of `reason`, since a typed `None` alone
    // would not distinguish an omitted field from JSON null.
    let body = map.to_body();
    let rows = body["models"].as_array().unwrap();
    let without = rows.iter().find(|m| m["id"] == "proj-bbbb").unwrap();
    assert!(
        without.get("reason").is_none(),
        "an ordinary row grew a field: {without}"
    );
}

/// Legacy completed handoffs have no `declared_at`. Load them as
/// `HandedOff`, enabling pick-up and removal, rather than `HandingOff`.
#[test]
fn a_completed_handoff_on_disk_loads_as_handed_off() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/registry-with-declared-at.json"
        ),
        &path,
    )
    .unwrap();

    let registry = Registry::load_or_create(&path).unwrap();
    for id in ["tunel-f0ca", "tunel-f2a9"] {
        let rec = registry.get(id).expect(id);
        assert_eq!(rec.state, ResidentState::HandedOff, "{id}");
        assert_eq!(
            rec.state_since, rec.last_trace_ts,
            "{id}: an old record's state time is taken from the only timestamp it has"
        );
    }
}

/// Legacy `declared_at` identifies an unconfirmed handoff kill. Preserve
/// that timestamp in `HandingOff` so sweeps can reconcile it.
#[test]
fn a_declared_handoff_on_disk_loads_as_handing_off() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/registry-with-declared-at.json"
        ),
        &path,
    )
    .unwrap();

    let registry = Registry::load_or_create(&path).unwrap();
    let rec = registry.get("mid-handoff-0001").expect("mid-handoff-0001");
    assert_eq!(rec.state, ResidentState::HandingOff);
    assert_eq!(rec.state_since, 1786124500000);
}

/// Omit `declared_at` on save after migration to `state_since`.
#[test]
fn a_migrated_registry_stops_carrying_the_old_field() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/registry-with-declared-at.json"
        ),
        &path,
    )
    .unwrap();

    {
        let mut registry = Registry::load_or_create(&path).unwrap();
        registry.touch_trace("tunel-f0ca", 42).unwrap();
    }

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("declared_at"),
        "the old field was written back"
    );
    assert!(
        text.contains("state_since"),
        "the new field was not written"
    );
}

/// Derive the target state from the lifecycle event and stamp the transition,
/// rather than accepting a caller-selected state.
#[test]
fn apply_moves_a_record_through_the_machine_and_stamps_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Running))
        .unwrap();

    let before = proto::frame::now_ms();
    let moved = registry
        .apply("proj-aaaa", &Event::HandoffDeclared)
        .unwrap();

    assert_eq!(moved, Some(ResidentState::HandingOff));
    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(rec.state, ResidentState::HandingOff);
    assert!(rec.state_since >= before);
}

/// A `Stay` must preserve the timestamp used by sweeps as a generation check.
#[test]
fn apply_writes_nothing_when_the_machine_stays_put() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Stopped))
        .unwrap();
    let stamped = registry.get("proj-aaaa").unwrap().state_since;
    // A save replaces the inode even if bytes are unchanged. Compare mtime
    // to detect writes that a content comparison would miss.
    let written_before = std::fs::metadata(&path).unwrap().modified().unwrap();

    let moved = registry
        .apply("proj-aaaa", &Event::HandoffDeclared)
        .unwrap();

    assert_eq!(moved, None);
    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(rec.state, ResidentState::Stopped);
    assert_eq!(
        rec.state_since, stamped,
        "a no-op moved the generation stamp"
    );
    let written_after = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(
        written_after, written_before,
        "a no-op wrote the file to disk"
    );
}

/// The lifecycle table determines whether `HarnessExited` ends a running record
/// or leaves a completed handoff unchanged.
#[test]
fn a_clean_exit_settles_a_running_record_and_leaves_a_transfer_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("live-aaaa", ResidentState::Running))
        .unwrap();
    registry
        .insert(record("gone-bbbb", ResidentState::HandedOff))
        .unwrap();

    assert_eq!(
        registry.apply("live-aaaa", &Event::HarnessExited).unwrap(),
        Some(ResidentState::Stopped)
    );
    assert_eq!(
        registry.apply("gone-bbbb", &Event::HarnessExited).unwrap(),
        None,
        "the kill that hands a session to a terminal was read as the session ending"
    );
    assert_eq!(
        registry.get("gone-bbbb").unwrap().state,
        ResidentState::HandedOff
    );
}

/// The registry applies `ConnectionRefused` under the registry lock so it
/// cannot overwrite a concurrent promotion from `Starting` to `Running`.
#[test]
fn a_refused_connection_is_recorded_only_over_a_launch_still_in_flight() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("new-aaaa", ResidentState::Starting))
        .unwrap();
    registry
        .insert(record("busy-bbbb", ResidentState::Running))
        .unwrap();

    assert_eq!(
        registry
            .apply("new-aaaa", &Event::ConnectionRefused)
            .unwrap(),
        Some(ResidentState::Stopped)
    );
    let reason = registry.get("new-aaaa").unwrap().reason.clone();
    assert!(
        reason.as_deref() == Some("Ended before it could be verified"),
        "the row carries no account of the refusal: {reason:?}"
    );

    assert_eq!(
        registry
            .apply("busy-bbbb", &Event::ConnectionRefused)
            .unwrap(),
        None,
        "an unverified claim wrote off a resident that had already spoken"
    );
    assert_eq!(
        registry.get("busy-bbbb").unwrap().state,
        ResidentState::Running
    );
}

/// Trace activity updates `last_trace_ts`, not `state_since`. Refreshing
/// the latter would indefinitely postpone reconciliation of a busy resident's
/// unconfirmed handoff.
#[test]
fn trace_activity_does_not_move_the_state_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::HandingOff))
        .unwrap();
    let stamped = registry.get("proj-aaaa").unwrap().state_since;

    registry
        .touch_trace("proj-aaaa", proto::frame::now_ms() + 5_000)
        .unwrap();
    registry
        .apply_activity(&[("proj-aaaa".to_string(), proto::frame::now_ms() + 9_000, 17)])
        .unwrap();

    assert_eq!(registry.get("proj-aaaa").unwrap().state_since, stamped);
}

/// Enable the child writer only when the parent process test supplies
/// a registry path. Ordinary suite runs leave the child test inactive.
const CHILD_REGISTRY: &str = "TUNEL_TEST_OBLIGATION_REGISTRY";

/// Save the pending trace mark atomically with the state transition and
/// its `state_since`. A later drain stamps its frame at append time, so the
/// mark must preserve the original event time separately.
#[test]
fn a_transition_records_the_mark_it_owes_beside_the_state_it_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Running))
        .unwrap();

    registry.apply("proj-aaaa", &Event::KillConfirmed).unwrap();

    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(rec.state, ResidentState::Stopped);
    assert_eq!(rec.marks_owed.len(), 1, "{:?}", rec.marks_owed);
    let owed = &rec.marks_owed[0];
    assert_eq!(owed.mark, MarkKind::Stopped);
    assert_eq!(
        owed.state_since, rec.state_since,
        "the obligation is stamped with something other than the transition's own time"
    );
    assert!(
        !owed.id.is_empty(),
        "an obligation nothing can remove by id"
    );
}

/// Assign distinct ids so draining can remove only marks actually appended.
/// Neither timestamp nor mark kind is unique across processes or milliseconds.
#[test]
fn two_obligations_on_one_record_carry_different_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Running))
        .unwrap();

    registry.apply("proj-aaaa", &Event::KillConfirmed).unwrap();
    registry.apply("proj-aaaa", &Event::Launched).unwrap();

    let owed = &registry.get("proj-aaaa").unwrap().marks_owed;
    assert_eq!(
        owed.iter().map(|o| o.mark).collect::<Vec<_>>(),
        vec![MarkKind::Stopped, MarkKind::Resumed],
        "the two transitions did not both record what they owed, in order"
    );
    assert_ne!(owed[0].id, owed[1].id);
}

/// Test all state/event pairs because `Launched` from `Starting` would queue
/// no mark even if the caller failed to guard `Stay`. In contrast, `mark`
/// uses the destination for sweeps and exits, so calling it after `Stay` can
/// produce a mark for a transition that never happened. Repeated
/// `Swept { liveness: Gone }` on `Stopped` would then queue a new stopped mark
/// on every reconciliation pass.
#[test]
fn no_event_that_moves_nothing_owes_anything_in_any_state() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();

    let mut events = vec![
        Event::HarnessSpoke,
        Event::Launched,
        Event::HandoffDeclared,
        Event::RestartDeclared,
        Event::KillConfirmed,
        Event::KillFailed,
        Event::HarnessExited,
        Event::ConnectionRefused,
    ];
    for liveness in [
        Liveness::Alive,
        Liveness::Gone,
        Liveness::Unknown("systemctl said nothing".into()),
    ] {
        events.push(Event::ShimLost {
            liveness: liveness.clone(),
        });
        events.push(Event::StartupDeadlinePassed {
            liveness: liveness.clone(),
        });
        events.push(Event::Swept { liveness });
    }

    let mut stayed = 0;
    for (n, ev) in events.iter().enumerate() {
        for (m, state) in [
            ResidentState::Starting,
            ResidentState::Running,
            ResidentState::HandingOff,
            ResidentState::HandedOff,
            ResidentState::Stopped,
            ResidentState::Unreachable,
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("proj-{n:02}{m:02}");
            registry.insert(record(&id, state)).unwrap();
            if registry.apply(&id, ev).unwrap().is_some() {
                continue;
            }
            stayed += 1;
            assert!(
                registry.get(&id).unwrap().marks_owed.is_empty(),
                "{state:?} + {ev:?} moved nothing and still owed {:?}",
                registry.get(&id).unwrap().marks_owed
            );
        }
    }
    assert_eq!(
        stayed, 73,
        "the pairs the machine leaves alone are 102 cells less the 29 that move"
    );
}

/// The CLI's `handoff` and `stop --interrupt` run separately from the daemon
/// that appends their trace marks. Persist the marks in their shared registry
/// before the CLI exits. Run the child writer in a separate process to prove
/// the mark remains readable after that process ends.
#[test]
fn an_obligation_written_by_one_process_outlives_it_and_is_read_by_another() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    {
        let mut registry = Registry::load_or_create(&path).unwrap();
        registry
            .insert(record("proj-aaaa", ResidentState::Running))
            .unwrap();
    }

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "child_writes_an_obligation_then_dies",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD_REGISTRY, &path)
        .status()
        .unwrap();
    assert!(status.success(), "the writing process failed: {status:?}");

    let registry = Registry::load_or_create(&path).unwrap();
    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(
        rec.state,
        ResidentState::Starting,
        "the interrupt's own state did not survive the process that wrote it"
    );
    assert_eq!(
        rec.marks_owed.iter().map(|o| o.mark).collect::<Vec<_>>(),
        vec![MarkKind::Interrupted],
        "the mark the dead process owed is not readable here"
    );
    assert_eq!(rec.marks_owed[0].state_since, rec.state_since);
}

/// The parent process test invokes this child to apply `RestartDeclared`,
/// the event used by `stop --interrupt`, then exit. Without the environment
/// variable this test does nothing.
#[test]
fn child_writes_an_obligation_then_dies() {
    let Ok(path) = std::env::var(CHILD_REGISTRY) else {
        return;
    };
    let mut registry = Registry::load_or_create(std::path::Path::new(&path)).unwrap();
    assert_eq!(
        registry
            .apply("proj-aaaa", &Event::RestartDeclared)
            .unwrap(),
        Some(ResidentState::Starting)
    );
}

/// A stopped subtype alone cannot explain an unconfirmed handoff. Copy
/// the transition reason into the pending mark as well as the activity row.
#[test]
fn an_obligation_carries_the_reason_the_transition_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::HandingOff))
        .unwrap();

    registry
        .apply(
            "proj-aaaa",
            &Event::Swept {
                liveness: Liveness::Gone,
            },
        )
        .unwrap();

    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(rec.marks_owed.len(), 1, "{:?}", rec.marks_owed);
    assert_eq!(rec.marks_owed[0].mark, MarkKind::Stopped);
    assert_eq!(
        rec.marks_owed[0].reason.as_deref(),
        rec.reason.as_deref(),
        "the record explains why this session is down and the trace does not"
    );
    assert!(
        rec.marks_owed[0]
            .reason
            .as_deref()
            .is_some_and(|why| why == "Handoff unconfirmed — stopped"),
        "the abandoned handover's account is not on the mark: {:?}",
        rec.marks_owed[0].reason
    );
}

/// The registry bounds the queue when trace appends keep failing or CLI
/// commands run while the daemon is down. It drops the oldest mark to preserve
/// recent events and continue accepting new marks when the queue is full.
#[test]
fn an_obligation_queue_nothing_drains_stops_at_the_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Stopped))
        .unwrap();

    // Append twice the cap, alternating `Resumed` and `Stopped` so the
    // newest retained mark is distinguishable.
    for _ in 0..MARKS_OWED_CAP {
        registry.apply("proj-aaaa", &Event::Launched).unwrap();
        registry.apply("proj-aaaa", &Event::KillConfirmed).unwrap();
    }

    let owed = &registry.get("proj-aaaa").unwrap().marks_owed;
    assert_eq!(owed.len(), MARKS_OWED_CAP, "the queue grew past its cap");
    assert_eq!(
        owed.last().unwrap().mark,
        MarkKind::Stopped,
        "the newest mark was dropped instead of the oldest"
    );
}

/// Trace append and mark removal are separate registry transactions.
/// Remove by id so marks another process appended between them remain pending.
#[test]
fn discharging_marks_removes_only_the_ones_named() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(record("proj-aaaa", ResidentState::Running))
        .unwrap();
    registry.apply("proj-aaaa", &Event::KillConfirmed).unwrap();
    let written = registry.get("proj-aaaa").unwrap().marks_owed[0].id.clone();
    // Simulate a transition appended after the drain read its queue but
    // before it removes completed marks.
    registry.apply("proj-aaaa", &Event::Launched).unwrap();

    assert_eq!(
        registry
            .discharge_marks("proj-aaaa", std::slice::from_ref(&written))
            .unwrap(),
        1
    );

    let owed = &registry.get("proj-aaaa").unwrap().marks_owed;
    assert_eq!(
        owed.iter().map(|o| o.mark).collect::<Vec<_>>(),
        vec![MarkKind::Resumed],
        "a mark that was never written was struck off with the ones that were"
    );
    assert_ne!(owed[0].id, written);
    // Reopen to check durable removal across the drain's two transactions.
    // Drop the first handle to release its lifetime file lock before reopening.
    drop(registry);
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert_eq!(reloaded.get("proj-aaaa").unwrap().marks_owed.len(), 1);
}

/// A concurrent forget may remove the record before its marks are cleared.
/// Treat absence as success to avoid a warning for an already removed session.
#[test]
fn discharging_marks_for_a_forgotten_record_is_not_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    assert_eq!(
        registry
            .discharge_marks("gone-0000", &["whatever".to_string()])
            .unwrap(),
        0
    );
}

/// Deployed registry files may omit fields added by newer builds.
#[test]
fn a_registry_written_before_the_last_seen_turn_existed_still_loads() {
    // Keep old records parseable so Stop can still obtain their unit names.
    // An absent turn id means no turn has been observed for import deduplication.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::write(
        &path,
        r#"{"tunel-abcd":{
            "model_id":"tunel-abcd","unit":"resident-tunel-abcd.service",
            "dir":"/srv/p","mandate_path":"/srv/p/agents/mandate.md",
            "session_id":null,"state":"stopped",
            "last_trace_ts":0,"disk_bytes":0,"harness":"codex"}}"#,
    )
    .unwrap();

    let registry = Registry::load_or_create(&path).expect("an old registry still loads");
    let rec = registry.get("tunel-abcd").expect("tunel-abcd");
    assert_eq!(rec.harness, Harness::Codex);
    assert_eq!(rec.last_seen_turn_id, None);
}

/// Records predating the model picker omit `harness_model`.
#[test]
fn a_registry_written_before_a_model_could_be_chosen_still_loads() {
    // An absent choice leaves model selection to the harness's configuration.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("registry.json");
    std::fs::write(
        &path,
        r#"{"tunel-abcd":{
            "model_id":"tunel-abcd","unit":"resident-tunel-abcd.service",
            "dir":"/srv/p","mandate_path":"/srv/p/agents/mandate.md",
            "session_id":null,"state":"stopped",
            "last_trace_ts":0,"disk_bytes":0,"harness":"codex"}}"#,
    )
    .unwrap();

    let registry = Registry::load_or_create(&path).expect("an old registry still loads");
    assert_eq!(
        registry
            .get("tunel-abcd")
            .expect("tunel-abcd")
            .harness_model,
        None
    );
}

/// Persist the choice because one-shot CLI relaunches recover it only
/// from the registry.
#[test]
fn a_chosen_model_survives_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.insert(rec("proj-aaaa")).unwrap();
        reg.set_harness_model("proj-aaaa", "sonnet").unwrap();
    }
    let reg = Registry::load_or_create(&path).unwrap();
    assert_eq!(
        reg.get("proj-aaaa")
            .expect("record survived")
            .harness_model
            .as_deref(),
        Some("sonnet")
    );
}

/// Persist the last observed turn to bound pick-up imports across daemon
/// restarts. Keeping it only in memory would reimport previously observed turns.
#[test]
fn the_last_witnessed_turn_survives_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        let mut r = rec("proj-aaaa");
        r.last_seen_turn_id = Some("turn-9".into());
        reg.insert(r).unwrap();
    }
    let reg = Registry::load_or_create(&path).unwrap();
    let got = reg.get("proj-aaaa").expect("record survived");
    assert_eq!(got.last_seen_turn_id.as_deref(), Some("turn-9"));
}

#[test]
fn legacy_rows_migrate_to_self_owned_independent_and_spawned_alias_rows_survive() {
    use proto::payload::ExecutionKind;
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut owner = serde_json::to_value(rec("owner-1111")).unwrap();
    owner["name"] = serde_json::json!("Owner");
    owner["session_id"] = serde_json::json!("session-owner");
    let mut child = serde_json::to_value(rec("child-2222")).unwrap();
    child["name"] = serde_json::json!("Worker");
    child["parent_id"] = serde_json::json!("owner-1111");
    child["origin"] = serde_json::json!("spawned");
    child["capabilities"]["can_spawn"] = serde_json::json!(true);
    for row in [&mut owner, &mut child] {
        let fields = row.as_object_mut().unwrap();
        fields.remove("execution");
    }
    let old: BTreeMap<_, _> = [
        ("owner-1111".to_string(), owner),
        ("child-2222".to_string(), child),
    ]
    .into_iter()
    .collect();
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();

    let registry = Registry::load_or_create(&path).unwrap();
    let owner = registry.get("owner-1111").unwrap();
    let child = registry.get("child-2222").unwrap();
    assert_eq!(owner.execution.kind, ExecutionKind::Independent);
    assert_eq!(owner.execution.execution_owner_id, "owner-1111");
    assert_eq!(owner.execution.authority_owner_id, "owner-1111");
    assert_eq!(owner.origin, ResidentOrigin::Operator);
    assert_eq!(child.execution.kind, ExecutionKind::Independent);
    assert_eq!(child.execution.execution_owner_id, "child-2222");
    assert_eq!(child.execution.authority_owner_id, "child-2222");
    assert_eq!(child.parent_id.as_deref(), Some("owner-1111"));
    assert_eq!(child.origin, ResidentOrigin::TunelSpawned);
    assert!(!child.capabilities.can_spawn);

    let projected = registry
        .models_body()
        .models
        .into_iter()
        .find(|row| row.id == "child-2222")
        .unwrap();
    assert_eq!(projected.execution_kind, Some(ExecutionKind::Independent));
    assert!(
        !projected.capabilities.unwrap().can_spawn,
        "the compatibility capability never reaches the phone as authority"
    );
}

#[test]
fn a_requested_spawn_capability_is_stored_and_projected_as_false() {
    use std::path::Path;

    let tmp = tempfile::tempdir().unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    let dir = Path::new("/projects/no-spawn-authority");
    let id = registry
        .reserve_named(
            dir,
            "Legacy capability",
            None,
            ResidentOrigin::Operator,
            ResidentCapabilities {
                coordinator: false,
                can_spawn: true,
            },
            |id| {
                let mut row = rec(id);
                row.dir = dir.to_path_buf();
                row
            },
        )
        .unwrap();
    assert!(!registry.get(&id).unwrap().capabilities.can_spawn);
    assert!(
        !registry
            .models_body()
            .models
            .into_iter()
            .find(|row| row.id == id)
            .unwrap()
            .capabilities
            .unwrap()
            .can_spawn
    );
}

fn hold_name(reg: &mut Registry, name: &str) -> String {
    let at = std::path::Path::new("/projects/elsewhere");
    reg.reserve_named(
        at,
        name,
        None,
        ResidentOrigin::Operator,
        ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        |id| {
            let mut r = rec(id);
            r.dir = at.to_path_buf();
            r
        },
    )
    .unwrap()
}

#[test]
fn a_default_name_is_the_folder_then_the_lowest_free_number() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let folder = std::path::Path::new("/projects/tunel");

    assert_eq!(reg.default_resident_name(folder).as_deref(), Some("tunel"));
    hold_name(&mut reg, "tunel");
    assert_eq!(
        reg.default_resident_name(folder).as_deref(),
        Some("tunel 2")
    );
    let second = hold_name(&mut reg, "tunel 2");
    assert_eq!(
        reg.default_resident_name(folder).as_deref(),
        Some("tunel 3")
    );
    hold_name(&mut reg, "tunel 3");

    reg.remove(&second).unwrap();
    assert_eq!(
        reg.default_resident_name(folder).as_deref(),
        Some("tunel 2")
    );
}

/// Clip the folder name before the numeric suffix, preserving the
/// distinguishing number within the name limit.
#[test]
fn a_default_name_is_clipped_to_fit_and_keeps_its_number_whole() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let max = proto::action::MAX_RESIDENT_NAME_CHARS;
    let long = "é".repeat(max + 10);
    let folder = std::path::PathBuf::from(format!("/projects/{long}"));

    let first = reg.default_resident_name(&folder).unwrap();
    assert_eq!(first, "é".repeat(max));
    hold_name(&mut reg, &first);
    let second = reg.default_resident_name(&folder).unwrap();
    assert_eq!(second, format!("{} 2", "é".repeat(max - 2)));
    assert_eq!(second.chars().count(), max);
    assert!(normalize_resident_name(&second).is_ok());
}

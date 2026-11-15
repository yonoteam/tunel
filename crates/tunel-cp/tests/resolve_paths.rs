//! Resolve link candidates against fresh disk state and send the answer to one phone.
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use proto::link::CpToTun;
use proto::payload::{ResolvePathsAnswer, ServerPayload, RESOLVE_PATHS, RESOLVE_PATHS_ANSWER};
use tunel_cp::daemon::frame;
use tunel_cp::registry::ResidentState;
use tunel_cp::resolve_paths::{
    resolve_candidates, strip_line_suffix, ResolveReason, RESOLVE_SKIP_DIRS,
    RESOLVE_WALK_MAX_ENTRIES,
};
use tunel_cp::testing::{
    deliver_and_settle, hold_all_worker_slots, register_resident_in, register_resident_with,
    scratch_dir, CpBuilder, TestCp,
};

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = scratch_dir("resolve-");
    let root = temp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    (temp, root.canonicalize().unwrap())
}

fn file(root: &Path, name: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "fixture").unwrap();
}

fn one(root: &Path, candidate: &str) -> (Option<String>, ResolveReason) {
    resolve_candidates(root, &[candidate.to_string()])
        .pop()
        .unwrap()
}

fn found(root: &Path, candidate: &str, expected: &str) {
    assert_eq!(
        one(root, candidate),
        (Some(expected.into()), ResolveReason::Found)
    );
}

#[test]
fn absolute_inside_root_resolves() {
    let (_temp, root) = fixture();
    file(&root, "docs/notes.pdf");
    found(
        &root,
        root.join("docs/notes.pdf").to_str().unwrap(),
        "docs/notes.pdf",
    );
}

#[test]
fn absolute_outside_root_is_outside_and_not_suffix_searched() {
    let (_temp, root) = fixture();
    file(&root, "copy/etc/passwd");
    assert_eq!(one(&root, "/etc/passwd"), (None, ResolveReason::Outside));
}

#[test]
fn relative_to_root_resolves() {
    let (_temp, root) = fixture();
    // Bare names deliberately cannot be rescued by suffix searching.
    file(&root, "Makefile");
    found(&root, "Makefile", "Makefile");
}

#[test]
fn relative_to_git_root_above_resolves_only_inside_root() {
    let (_temp, root) = fixture();
    std::fs::create_dir(root.parent().unwrap().join(".git")).unwrap();
    file(&root, "docs/notes.pdf");
    file(root.parent().unwrap(), "outside/secret.pdf");
    found(&root, "work/docs/notes.pdf", "docs/notes.pdf");
    assert_eq!(one(&root, "outside/secret.pdf").0, None);
    // An outside git-root file is not a rule-c hit. An in-root suffix can
    // still satisfy rule d, unlike an outside absolute request.
    file(&root, "copy/outside/secret.pdf");
    found(&root, "outside/secret.pdf", "copy/outside/secret.pdf");
    // The nearest marker wins, including a worktree-style .git file.
    std::fs::write(root.join(".git"), "gitdir: elsewhere").unwrap();
    assert_eq!(
        one(&root, "work/docs/notes.pdf"),
        (None, ResolveReason::Absent)
    );
}

#[test]
fn unique_suffix_resolves() {
    let (_temp, root) = fixture();
    file(&root, "a/docs/notes.pdf");
    found(&root, "notes.pdf", "a/docs/notes.pdf");
    found(&root, "docs/notes.pdf", "a/docs/notes.pdf");
    assert_eq!(one(&root, "oc/notes.pdf"), (None, ResolveReason::Absent));
}

#[test]
fn ambiguous_suffix_is_none() {
    let (_temp, root) = fixture();
    file(&root, "a/notes.pdf");
    file(&root, "b/notes.pdf");
    assert_eq!(one(&root, "notes.pdf"), (None, ResolveReason::Ambiguous));
}

#[test]
fn a_bare_word_never_suffix_matches() {
    let (_temp, root) = fixture();
    file(&root, "x/proto");
    file(&root, "Makefile");
    assert_eq!(one(&root, "proto"), (None, ResolveReason::Absent));
    found(&root, "Makefile", "Makefile");
}

#[test]
fn a_lone_extension_is_none() {
    let (_temp, root) = fixture();
    file(&root, "x/report.pdf");
    assert_eq!(one(&root, ".pdf"), (None, ResolveReason::Absent));
}

#[test]
fn line_suffixes_are_stripped() {
    let (_temp, root) = fixture();
    file(&root, "notes.pdf");
    for candidate in ["notes.pdf:12", "notes.pdf:12-19", "notes.pdf:12:4"] {
        assert_eq!(strip_line_suffix(candidate), "notes.pdf");
        found(&root, candidate, "notes.pdf");
    }
    for candidate in [
        "notes.pdf:word",
        "notes.pdf:",
        "notes.pdf:1-x",
        "notes.pdf:1:4x",
    ] {
        assert_eq!(strip_line_suffix(candidate), candidate);
    }
}

#[test]
fn a_directory_is_none() {
    let (_temp, root) = fixture();
    std::fs::create_dir(root.join("folder.pdf")).unwrap();
    assert_eq!(one(&root, "folder.pdf"), (None, ResolveReason::Absent));
}

#[test]
fn a_symlinked_directory_is_not_walked() {
    let (_temp, root) = fixture();
    file(&root, "original/notes.pdf");
    symlink(root.join("original"), root.join("alias")).unwrap();
    found(&root, "notes.pdf", "original/notes.pdf");
}

#[test]
fn a_symlink_escaping_root_is_none() {
    let (temp, root) = fixture();
    file(temp.path(), "outside.pdf");
    std::fs::create_dir(root.join("nested")).unwrap();
    symlink(
        temp.path().join("outside.pdf").canonicalize().unwrap(),
        root.join("nested/link.pdf"),
    )
    .unwrap();
    assert_eq!(one(&root, "link.pdf").0, None);
    assert_eq!(one(&root, "nested/link.pdf").0, None);
}

#[test]
fn a_symlinked_root_resolves_like_read() {
    let (temp, root) = fixture();
    file(&root, "notes.pdf");
    let alias = temp.path().join("alias");
    symlink(&root, &alias).unwrap();
    let read_root = tunel_cp::read::session_root(&alias).unwrap();
    assert!(tunel_cp::read::names_a_regular_file(
        &read_root,
        "notes.pdf"
    ));
    found(&alias, "notes.pdf", "notes.pdf");
    found(
        &alias,
        root.join("notes.pdf").to_str().unwrap(),
        "notes.pdf",
    );
}

#[test]
fn dotdot_climbing_out_is_none() {
    let (_temp, root) = fixture();
    file(&root, "notes.pdf");
    assert_eq!(one(&root, "../notes.pdf").0, None);
    assert_eq!(one(&root, "a/../../notes.pdf").0, None);
    let above = format!("{}/../work/notes.pdf", root.display());
    // Lexically this is back inside the root, so it is the root's own file.
    found(&root, &above, "notes.pdf");
    let outside = format!("{}/../outside.pdf", root.display());
    assert_eq!(one(&root, &outside), (None, ResolveReason::Outside));
}

#[test]
fn dot_and_dotdot_are_normalised_before_the_interpreter() {
    let (_temp, root) = fixture();
    file(&root, "notes.pdf");
    file(&root, "scripts/x.sh");
    found(&root, "./notes.pdf", "notes.pdf");
    found(&root, "a/../notes.pdf", "notes.pdf");
    found(&root, "./scripts/./x.sh:12", "scripts/x.sh");
    found(
        &root,
        root.join("scripts/../notes.pdf").to_str().unwrap(),
        "notes.pdf",
    );
    // A normalised spelling still takes part in the suffix search.
    file(&root, "deep/inner/only.pdf");
    found(&root, "./inner/only.pdf", "deep/inner/only.pdf");
}

#[test]
fn skip_dirs_are_not_walked() {
    let (_temp, root) = fixture();
    let expected = [
        "node_modules",
        "target",
        ".git",
        ".worktrees",
        "__pycache__",
        ".venv",
        ".cache",
        ".npm",
        ".cargo",
        ".rustup",
        "micromamba",
        ".local",
        ".mozilla",
        "snap",
        "tmp",
    ];
    assert_eq!(RESOLVE_SKIP_DIRS, expected);
    for skip in expected {
        file(&root, &format!("{skip}/hidden.pdf"));
    }
    assert_eq!(one(&root, "hidden.pdf"), (None, ResolveReason::Absent));
    // Skips limit only suffix searching; an exact name remains readable.
    found(&root, "target/hidden.pdf", "target/hidden.pdf");
}

#[test]
fn the_walk_cap_makes_suffix_none_with_reason_cap() {
    let (_temp, root) = fixture();
    file(&root, "nested/needle.pdf");
    for i in 0..RESOLVE_WALK_MAX_ENTRIES {
        std::fs::write(root.join(format!("nested/f{i:06}")), "").unwrap();
    }
    assert_eq!(one(&root, "needle.pdf"), (None, ResolveReason::Cap));
    found(&root, "nested/needle.pdf", "nested/needle.pdf");
}

#[test]
fn an_unreadable_subtree_makes_suffix_none_with_reason_unreadable() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_temp, root) = fixture();
    file(&root, "visible/notes.pdf");
    file(&root, "unreadable/hidden.pdf");
    let dir = root.join("unreadable");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let answer = one(&root, "notes.pdf");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(answer, (None, ResolveReason::Unreadable));
}

#[test]
fn a_file_created_after_a_previous_call_makes_the_name_ambiguous() {
    let (_temp, root) = fixture();
    file(&root, "a/notes.pdf");
    found(&root, "notes.pdf", "a/notes.pdf");
    file(&root, "b/notes.pdf");
    assert_eq!(one(&root, "notes.pdf"), (None, ResolveReason::Ambiguous));
}

#[test]
fn uncarriable_paths_and_control_characters_are_none() {
    let (_temp, root) = fixture();
    let long = format!("{}/notes.pdf", vec!["x".repeat(180); 5].join("/"));
    file(&root, &long);
    file(&root, "nested/bad\nname.pdf");
    assert_eq!(one(&root, "notes.pdf").0, None);
    assert_eq!(one(&root, "bad\nname.pdf").0, None);
    assert_eq!(one(&root, "").0, None);
}

#[test]
fn a_non_utf8_parent_counts_toward_ambiguity_but_cannot_be_a_link() {
    use std::os::unix::ffi::OsStringExt;
    let (_temp, root) = fixture();
    file(&root, "visible/notes.pdf");
    let unnameable = root.join(std::ffi::OsString::from_vec(b"parent-\xff".to_vec()));
    std::fs::create_dir(&unnameable).unwrap();
    std::fs::write(unnameable.join("notes.pdf"), "second match").unwrap();
    std::fs::write(unnameable.join("unique.pdf"), "not a wire path").unwrap();
    assert_eq!(one(&root, "notes.pdf"), (None, ResolveReason::Ambiguous));
    assert_eq!(one(&root, "unique.pdf").0, None);
}

fn ask(model: &str, candidates: &[&str]) -> proto::frame::Frame {
    frame(
        "control",
        None,
        RESOLVE_PATHS,
        serde_json::json!({
            "model_id": model, "nonce": "resolve-1", "candidates": candidates,
            "device_id": "not-the-phone"
        }),
    )
}

fn answer(messages: Vec<CpToTun>) -> ResolvePathsAnswer {
    let direct: Vec<_> = messages
        .iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } => Some((device_id, frame)),
            _ => None,
        })
        .collect();
    assert_eq!(direct.len(), 1, "link messages: {messages:?}");
    let (device, frame) = direct[0];
    assert_eq!(device, "asking-phone");
    assert_eq!(frame.kind, RESOLVE_PATHS_ANSWER);
    assert_eq!(frame.seq, 0);
    assert_eq!(frame.channel, "control");
    assert_eq!(frame.model_id, None);
    assert!(!messages
        .iter()
        .any(|m| matches!(m, CpToTun::Deliver { .. })));
    let answer = ResolvePathsAnswer::from_body(frame.body.as_ref().unwrap()).unwrap();
    assert_eq!(answer.nonce, "resolve-1");
    answer
}

fn control_log(cp: &TestCp) -> String {
    let store = tunel_cp::store::TraceStore::open(&cp.cfg.store_dir, u64::MAX).unwrap();
    std::fs::read_to_string(store.channel_path("control")).unwrap_or_default()
}

#[test]
fn resolve_paths_answers_directly_to_the_asking_device() {
    let cp = CpBuilder::new_temp_collecting();
    let root = cp.dir.path().join("work");
    file(&root, "nested/notes.pdf");
    register_resident_in(
        &cp.cfg.registry_path,
        "resident",
        ResidentState::Running,
        &root,
    );
    let before = control_log(&cp);
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        ask("resident", &["notes.pdf", "absent.pdf"]),
    );
    let result = answer(cp.sent());
    assert!(!result.busy);
    assert_eq!(
        result.results.unwrap(),
        vec![
            Some(proto::payload::ResolvedPath {
                path: "nested/notes.pdf".into()
            }),
            None
        ]
    );
    assert_eq!(control_log(&cp), before);
}

#[test]
fn resolve_paths_is_busy_when_the_pool_is_full() {
    let cp = CpBuilder::new_temp_collecting();
    let before = control_log(&cp);
    let slots = hold_all_worker_slots(&cp.cp);
    cp.deliver(proto::link::TunToCp::Inbound {
        device_id: "asking-phone".into(),
        frame: ask("resident", &["notes.pdf"]),
    })
    .unwrap();
    let result = answer(cp.sent());
    assert!(result.busy);
    assert_eq!(result.results, None);
    assert_eq!(control_log(&cp), before);
    drop(slots);
}

#[test]
fn a_refused_root_answers_null_for_every_candidate() {
    let cp = CpBuilder::new_temp_collecting();
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        ask("absent", &["notes.pdf", "other.pdf"]),
    );
    assert_eq!(answer(cp.sent()).results, Some(vec![None, None]));
}

#[test]
fn malformed_resolve_requests_do_not_touch_the_disk_or_answer() {
    let cp = CpBuilder::new_temp_collecting();
    let mut request = ask("resident", &["notes.pdf"]);
    request.body.as_mut().unwrap()["nonce"] = serde_json::json!("x".repeat(129));
    deliver_and_settle(&cp.cp, "asking-phone", request);
    assert!(cp.sent().is_empty());
    assert_eq!(control_log(&cp), "");
}

/// Every `request_refused` the link carried, as `(device, command, nonce)`.
fn refusals(messages: &[CpToTun]) -> Vec<(String, String, String)> {
    messages
        .iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame }
                if frame.kind == proto::payload::REQUEST_REFUSED =>
            {
                let body = proto::payload::RequestRefused::from_body(frame.body.as_ref()?).ok()?;
                Some((device_id.clone(), body.command, body.nonce))
            }
            _ => None,
        })
        .collect()
}

/// A request whose body does not read as a `resolve_paths`, but whose nonce
/// does, is answered to the asking device by that nonce, so the phone ends
/// the request now rather than at its deadline. Nothing is resolved.
#[test]
fn an_unreadable_request_with_a_readable_nonce_is_refused() {
    let cp = CpBuilder::new_temp_collecting();
    let mut request = ask("resident", &["notes.pdf"]);
    request.body.as_mut().unwrap()["candidates"] = serde_json::json!("notes.pdf");
    deliver_and_settle(&cp.cp, "asking-phone", request);
    let messages = cp.sent();
    assert_eq!(
        refusals(&messages),
        [(
            "asking-phone".to_string(),
            RESOLVE_PATHS.to_string(),
            "resolve-1".to_string()
        )],
        "link messages: {messages:?}"
    );
    assert_eq!(messages.len(), 1, "link messages: {messages:?}");
    assert_eq!(control_log(&cp), "");
}

/// A nonce that could not have come from this app — wider than any nonce is
/// held to, empty, or not a string — correlates with nothing, so nothing is
/// sent for it.
#[test]
fn an_unreadable_nonce_is_not_answered() {
    for nonce in [
        serde_json::json!("x".repeat(129)),
        serde_json::json!(""),
        serde_json::json!(7),
    ] {
        let cp = CpBuilder::new_temp_collecting();
        let mut request = ask("resident", &["notes.pdf"]);
        request.body.as_mut().unwrap()["nonce"] = nonce.clone();
        request.body.as_mut().unwrap()["candidates"] = serde_json::json!("notes.pdf");
        deliver_and_settle(&cp.cp, "asking-phone", request);
        assert!(cp.sent().is_empty(), "nonce {nonce}: {:?}", cp.sent());
    }
}

#[test]
fn a_native_child_resolves_against_its_owner_file_root() {
    use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
    use tunel_cp::registry::{NativeAdmission, NativeObservation, Registry};
    let temp = scratch_dir("resolve-native-");
    // Socket syscalls need the short relative spelling even when tempfile
    // returns an absolute path in a deep worktree.
    let relative =
        Path::new("../../tmp/multi-resident-workspaces").join(temp.path().file_name().unwrap());
    let builder = CpBuilder::new(&relative);
    let cfg = builder.config();
    let owner = temp.path().join("owner");
    let other = temp.path().join("child-claimed");
    file(&owner, "owner.pdf");
    file(&other, "child.pdf");
    let owner = owner.canonicalize().unwrap();
    register_resident_with(&cfg.registry_path, "owner", ResidentState::Running, |r| {
        r.dir = owner.clone();
        r.session_id = Some("harness-session".into());
    });
    let key = tunel_cp::native::NativeKey {
        execution_owner_id: "owner".into(),
        harness_session_id: "harness-session".into(),
        native_agent_id: "child".into(),
    };
    let capabilities = NativeCapabilities {
        file_root: true,
        ..Default::default()
    };
    tunel_cp::native::NativeStore::open(&cfg.store_dir)
        .unwrap()
        .bind(
            key.clone(),
            1,
            NativeExecutionScope::OwnerUnit,
            NativeState::Running,
            capabilities,
            1,
        )
        .unwrap();
    let child;
    {
        let policy = tunel_cp::grant::AuthorityPolicy::compile(tunel_cp::grant::PolicyInput {
            writable_roots: vec![owner.clone()],
            readonly_pins: vec![],
            permanent_exclusions: vec![],
            sandbox: tunel_cp::grant::ResolvedSandbox::Unrestricted,
        })
        .unwrap();
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .set_launch_authority("owner", "generation", policy.clone())
            .unwrap();
        assert!(registry
            .register_authority(
                "owner",
                "generation",
                &policy.revision,
                tunel_cp::grant::ResolvedSandbox::Unrestricted
            )
            .unwrap());
        child = registry
            .adopt_native(
                key,
                NativeObservation {
                    scope: NativeExecutionScope::OwnerUnit,
                    state: NativeState::Running,
                    capabilities,
                    display_name_hint: None,
                    reported_cwd: Some(other.clone()),
                    new_activation: false,
                },
                |_| NativeAdmission::Allowed,
            )
            .unwrap()
            .0;
        let mut record = registry.get(&child).unwrap().clone();
        record.dir = other;
        registry.insert(record).unwrap();
    }
    let listener = std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap();
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    deliver_and_settle(
        &cp,
        "asking-phone",
        ask(&child, &["owner.pdf", "child.pdf"]),
    );
    let result = answer(link.sent());
    assert_eq!(
        result.results.unwrap(),
        vec![
            Some(proto::payload::ResolvedPath {
                path: "owner.pdf".into()
            }),
            None
        ]
    );
    tunel_cp::testing::shutdown(&cp);
}

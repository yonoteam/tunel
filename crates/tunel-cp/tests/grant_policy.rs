use std::fs;
use std::path::{Path, PathBuf};

use tunel_cp::grant::{AuthorityPolicy, PathClassification, PolicyInput, ResolvedSandbox};
use tunel_cp::launcher::{LaunchSpec, ResidentLimits};

fn directory(path: &Path) {
    fs::create_dir_all(path).unwrap();
}

fn compile(
    writable_roots: Vec<PathBuf>,
    readonly_pins: Vec<PathBuf>,
    permanent_exclusions: Vec<PathBuf>,
    sandbox: ResolvedSandbox,
) -> AuthorityPolicy {
    AuthorityPolicy::compile(PolicyInput {
        writable_roots,
        readonly_pins,
        permanent_exclusions,
        sandbox,
    })
    .unwrap()
}

fn child_launch_spec(dir: &Path, home: &Path) -> LaunchSpec {
    LaunchSpec {
        model_id: "child".to_string(),
        unit: "resident-child.service".to_string(),
        dir: dir.to_path_buf(),
        resident_bin: PathBuf::from("/usr/bin/tunel-resident"),
        harness_bin: "/usr/bin/claude".to_string(),
        harness: proto::harness::Harness::ClaudeCode,
        adapter_socket: home.join("adapter.sock"),
        tunnel_socket: home.join("cp.sock"),
        registry_path: home.join("registry.json"),
        store_dir: home.join("store"),
        user: "test-user".to_string(),
        home: home.to_path_buf(),
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_policy: None,
        limits: ResidentLimits::default(),
        sandbox_bin: tunel_cp::sandbox_policy::DEFAULT_SANDBOX_BIN.into(),
    }
}

fn child_roots(dir: &Path, home: &Path) -> Vec<PathBuf> {
    std::iter::once(dir.to_path_buf())
        .chain(tunel_cp::launcher::writable_state_dirs(
            home,
            proto::harness::Harness::ClaudeCode,
        ))
        .collect()
}

#[test]
fn workspace_and_ordinary_descendant_roots_are_already_authorized() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let child = workspace.join("child");
    directory(&child);
    let policy = compile(
        vec![workspace.clone()],
        vec![],
        vec![],
        ResolvedSandbox::Unrestricted,
    );

    assert_eq!(
        policy.classify_root(&workspace).unwrap(),
        PathClassification::AlreadyAuthorized
    );
    assert_eq!(
        policy.classify_root(&child).unwrap(),
        PathClassification::AlreadyAuthorized
    );
}

#[test]
fn a_sensitive_nested_pin_is_reported_even_under_a_writable_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = home.join("project");
    let ssh = workspace.join(".ssh");
    directory(&ssh);
    let policy = compile(
        vec![workspace],
        vec![ssh.clone()],
        vec![],
        ResolvedSandbox::Unrestricted,
    );

    assert_eq!(
        policy.classify_root(&ssh).unwrap(),
        PathClassification::Expansion {
            readonly_pins: vec![ssh],
            permanent_exclusions: vec![],
        }
    );
}

#[test]
fn permanent_exclusion_refuses_descendant_but_names_ancestor_hole() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let control = workspace.join("state");
    let trace = control.join("trace.sock");
    directory(&trace);
    let policy = compile(
        vec![workspace.clone()],
        vec![],
        vec![control.clone()],
        ResolvedSandbox::Unrestricted,
    );

    assert_eq!(
        policy.classify_root(&trace).unwrap(),
        PathClassification::Refused {
            exclusion: control.clone()
        }
    );
    assert_eq!(
        policy.classify_root(&workspace).unwrap(),
        PathClassification::Expansion {
            readonly_pins: vec![],
            permanent_exclusions: vec![control],
        }
    );
}

#[test]
fn baseline_control_updater_adapter_and_relay_exclusions_refuse_exact_roots_and_survive_ancestors()
{
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = home.join("workspace");
    directory(&workspace);
    let spec = child_launch_spec(&workspace, &home);
    let policy = tunel_cp::launcher::baseline_authority_policy(&spec).unwrap();
    assert!(policy
        .permanent_exclusions
        .iter()
        .any(|path| path.starts_with("/var/lib/tunel-updated")));
    assert!(policy
        .permanent_exclusions
        .iter()
        .any(|path| path.starts_with("/run/tunel-updated")));
    assert!(policy
        .permanent_exclusions
        .iter()
        .any(|path| path == &spec.adapter_socket));
    assert!(policy
        .permanent_exclusions
        .iter()
        .any(|path| path == Path::new(tunel_cp::mcp::RELAY_SOCKET_PATH)));

    for exclusion in &policy.permanent_exclusions {
        assert!(
            matches!(
                policy.classify_root(exclusion).unwrap(),
                PathClassification::Refused { .. }
            ),
            "{} was not a hard refusal",
            exclusion.display()
        );
    }
    let ancestor = policy
        .classify_grant_root(Path::new("/"), &home, &[])
        .unwrap();
    assert_eq!(ancestor.permanent_exclusions, policy.permanent_exclusions);
    assert!(ancestor
        .warnings
        .contains(&tunel_cp::grant::GrantWarning::PermanentExclusions));
}

#[test]
fn path_symlink_substitution_is_refused_before_classification() {
    let temp = tempfile::tempdir().unwrap();
    let actual = temp.path().join("actual");
    let alias = temp.path().join("alias");
    directory(&actual);
    std::os::unix::fs::symlink(&actual, &alias).unwrap();
    let policy = compile(vec![actual], vec![], vec![], ResolvedSandbox::Unrestricted);

    let error = policy.classify_root(&alias).unwrap_err();
    assert!(error.to_string().contains("symlink"), "{error}");
}

#[test]
fn lexical_parent_components_and_dangling_symlinks_do_not_hide_substitution() {
    let temp = tempfile::tempdir().unwrap();
    let actual = temp.path().join("actual");
    let alias = temp.path().join("alias");
    directory(&actual);
    std::os::unix::fs::symlink(&actual, &alias).unwrap();
    let dangling = temp.path().join("dangling");
    std::os::unix::fs::symlink(temp.path().join("missing"), &dangling).unwrap();
    let policy = compile(
        vec![temp.path().to_path_buf()],
        vec![],
        vec![],
        ResolvedSandbox::Unrestricted,
    );

    assert!(policy.classify_root(&alias.join("../actual")).is_err());
    assert!(policy.classify_root(&dangling).is_err());
}

#[test]
fn grant_classification_names_other_workspaces_broad_roots_and_sensitive_warnings() {
    use tunel_cp::grant::{GrantWarning, RegisteredWorkspace};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let owner = home.join("owner");
    let other = home.join("other");
    let ssh = home.join(".ssh");
    let secret = home.join(".config/secrets");
    let config = home.join(".claude/settings.json");
    let shell = home.join(".bashrc");
    for path in [&owner, &other, &ssh, &secret, config.parent().unwrap()] {
        directory(path);
    }
    for path in [&config, &shell] {
        fs::write(path, "test").unwrap();
    }
    let policy = compile(
        vec![owner.clone()],
        vec![ssh.clone(), secret.clone(), config.clone(), shell.clone()],
        vec![
            home.join(".local/share/tunel"),
            home.join(".cache/tunel"),
            home.join(".local/state/tunel"),
            home.join(".config/systemd/user"),
        ],
        ResolvedSandbox::Unrestricted,
    );
    let workspaces = [RegisteredWorkspace {
        resident_id: "other-resident".into(),
        root: other.clone(),
    }];

    let other_class = policy
        .classify_grant_root(&other, &home, &workspaces)
        .unwrap();
    assert!(other_class
        .warnings
        .contains(&GrantWarning::OtherWorkspace {
            resident_id: "other-resident".into(),
            root: other,
        }));

    let home_class = policy
        .classify_grant_root(&home, &home, &workspaces)
        .unwrap();
    assert!(home_class.warnings.contains(&GrantWarning::HomeOrRoot));
    assert!(home_class.warnings.iter().any(|warning| matches!(warning, GrantWarning::SensitivePins(paths) if paths.len() == 4 && paths.contains(&config) && paths.contains(&secret) && paths.contains(&shell) && paths.contains(&ssh))));
    assert!(!home_class.permanent_exclusions.is_empty());

    let root_class = policy
        .classify_grant_root(Path::new("/"), &home, &workspaces)
        .unwrap();
    assert!(root_class.warnings.contains(&GrantWarning::HomeOrRoot));
    assert_eq!(root_class.readonly_pins.len(), 4);
    assert!(!root_class.permanent_exclusions.is_empty());
}

#[test]
fn every_sensitive_root_from_the_launcher_compiler_is_classified_as_a_pin() {
    use tunel_cp::grant::GrantWarning;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    directory(&home);
    let pins =
        tunel_cp::launcher::sensitive_authority_pins(&home, proto::harness::Harness::ClaudeCode);
    assert!(pins.iter().any(|path| path.ends_with(".ssh")));
    assert!(pins.iter().any(|path| path.ends_with(".config/secrets")));
    assert!(pins
        .iter()
        .any(|path| path.ends_with("settings.json") || path.ends_with("config.toml")));
    assert!(pins.iter().any(|path| path.ends_with(".bashrc")));
    let policy = compile(
        vec![temp.path().join("owner")],
        pins.clone(),
        vec![],
        ResolvedSandbox::Unrestricted,
    );
    for pin in &pins {
        let classification = policy.classify_grant_root(pin, &home, &[]).unwrap();
        assert!(
            classification.warnings.iter().any(|warning| {
                matches!(warning, GrantWarning::SensitivePins(paths) if paths.contains(pin))
            }),
            "missing sensitive warning for {}",
            pin.display()
        );
    }
}

#[test]
fn an_approved_expansion_lifts_only_the_exact_enumerated_nested_pins() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = home.join("project");
    let ssh = home.join(".ssh");
    let config = home.join(".claude/settings.json");
    let secrets = home.join(".config/secrets");
    let control = home.join(".local/share/tunel");
    for path in [&project, &ssh, config.parent().unwrap(), &secrets, &control] {
        directory(path);
    }
    fs::write(&config, "settings").unwrap();
    let permanent = vec![control.clone()];
    let baseline = compile(
        vec![project.clone()],
        vec![ssh.clone(), config.clone(), secrets.clone()],
        permanent.clone(),
        ResolvedSandbox::Unrestricted,
    );
    let classification = baseline.classify_root(&home).unwrap();
    let requested = match classification {
        PathClassification::Expansion { readonly_pins, .. } => readonly_pins,
        other => panic!("expected expansion, got {other:?}"),
    };
    let expanded = baseline.expand_root(&home, &requested).unwrap();
    assert!(expanded.writable_roots.contains(&home));
    assert_eq!(expanded.permanent_exclusions, baseline.permanent_exclusions);
    assert!(expanded.readonly_pins.is_empty());

    let partial = baseline
        .expand_root(&home, std::slice::from_ref(&ssh))
        .unwrap();
    assert!(partial.readonly_pins.contains(&config));
    assert!(partial.readonly_pins.contains(&secrets));
    assert!(!partial.readonly_pins.contains(&ssh));

    let unenumerated = baseline.expand_root(&home, &[]).unwrap();
    assert_eq!(unenumerated.readonly_pins, baseline.readonly_pins);
    assert_eq!(unenumerated.permanent_exclusions, permanent);
}

#[test]
fn requested_ancestor_of_protected_descendants_reports_every_relevant_category() {
    use tunel_cp::grant::{GrantWarning, RegisteredWorkspace};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("ancestor");
    let sensitive = root.join(".ssh");
    let private = root.join("state-cp/adapter.sock");
    let other = root.join("other-workspace");
    for path in [&sensitive, &private, &other] {
        directory(path);
    }
    let policy = compile(
        vec![temp.path().join("owner")],
        vec![sensitive.clone()],
        vec![private.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let result = policy
        .classify_grant_root(
            &root,
            &root.join("home"),
            &[RegisteredWorkspace {
                resident_id: "peer".into(),
                root: other,
            }],
        )
        .unwrap();
    assert_eq!(result.readonly_pins, vec![sensitive]);
    assert_eq!(result.permanent_exclusions, vec![private]);
    assert!(result.warnings.contains(&GrantWarning::PermanentExclusions));
    assert!(result.warnings.iter().any(|warning| matches!(warning, GrantWarning::SensitivePins(paths) if paths.contains(&root.join(".ssh")))));
    assert!(result.warnings.contains(&GrantWarning::OtherWorkspace {
        resident_id: "peer".into(),
        root: root.join("other-workspace")
    }));
}

#[test]
fn subset_checks_keep_nested_pins_and_permanent_socket_exclusions() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let child_root = workspace.join("child");
    let pin = workspace.join(".config/secrets");
    let excluded = workspace.join("state/adapter.sock");
    directory(&child_root);
    let outside_grant = temp.path().join("outside-grant");
    directory(&outside_grant);
    directory(pin.parent().unwrap());
    fs::write(&pin, "secret").unwrap();
    directory(excluded.parent().unwrap());
    fs::write(&excluded, "socket placeholder").unwrap();

    let parent = compile(
        vec![workspace.clone(), outside_grant.clone()],
        vec![pin.clone()],
        vec![excluded.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let baseline = tunel_cp::grant::ChildAuthorityBaseline::from_launch_spec(&child_launch_spec(
        &child_root,
        &workspace,
    ))
    .unwrap();
    let child = compile(
        child_roots(&child_root, &workspace),
        vec![pin.clone()],
        vec![excluded.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let child_with_explicit_baseline = compile(
        child_roots(&child_root, &workspace),
        vec![pin.clone()],
        vec![excluded.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let child_missing_pin = compile(
        child_roots(&child_root, &workspace),
        vec![],
        vec![excluded.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let child_missing_exclusion = compile(
        child_roots(&child_root, &workspace),
        vec![pin.clone()],
        vec![],
        ResolvedSandbox::Unrestricted,
    );
    let child_with_unrelated_parent_grant = compile(
        child_roots(&child_root, &workspace)
            .into_iter()
            .chain(std::iter::once(outside_grant.clone()))
            .collect(),
        vec![pin.clone()],
        vec![excluded],
        ResolvedSandbox::Unrestricted,
    );

    let mut expected_roots = child_roots(&child_root, &workspace);
    expected_roots.sort();
    assert_eq!(child.writable_roots, expected_roots);
    assert!(!child.writable_roots.contains(&outside_grant));
    assert!(child.is_subset_of(&parent));
    assert!(child.is_child_policy_subset_of(&parent, &baseline));
    assert!(child_with_explicit_baseline.is_child_policy_subset_of(&parent, &baseline));
    assert!(!child_missing_pin.is_subset_of(&parent));
    assert!(!child_missing_exclusion.is_subset_of(&parent));
    // A generic subset check correctly sees that these roots are all parent
    // roots, but a child launch must not copy an unrelated grant into a child.
    assert!(child_with_unrelated_parent_grant.is_subset_of(&parent));
    assert!(!child_with_unrelated_parent_grant.is_child_policy_subset_of(&parent, &baseline));
}

#[test]
fn child_policy_rejects_unrelated_parent_grant_even_when_listed_as_baseline() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let child_root = workspace.join("child");
    let outside_grant = temp.path().join("outside-grant");
    let pin = workspace.join(".config/secrets");
    let excluded = workspace.join("state/control.sock");
    directory(&child_root);
    directory(&outside_grant);
    directory(pin.parent().unwrap());
    fs::write(&pin, "secret").unwrap();
    directory(excluded.parent().unwrap());
    fs::write(&excluded, "socket placeholder").unwrap();

    let parent = compile(
        vec![workspace.clone(), outside_grant.clone()],
        vec![pin.clone()],
        vec![excluded.clone()],
        ResolvedSandbox::Unrestricted,
    );
    let baseline = tunel_cp::grant::ChildAuthorityBaseline::from_launch_spec(&child_launch_spec(
        &child_root,
        &workspace,
    ))
    .unwrap();
    let child_with_outside_grant = compile(
        child_roots(&child_root, &workspace)
            .into_iter()
            .chain(std::iter::once(outside_grant.clone()))
            .collect(),
        vec![pin],
        vec![excluded],
        ResolvedSandbox::Unrestricted,
    );

    assert!(child_with_outside_grant.is_subset_of(&parent));
    assert!(!child_with_outside_grant.is_child_policy_subset_of(&parent, &baseline));
}

#[test]
fn constrained_codex_roots_are_part_of_the_effective_subset() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let child_root = workspace.join("child");
    directory(&child_root);
    let parent = compile(
        vec![workspace.clone()],
        vec![],
        vec![],
        ResolvedSandbox::Restricted {
            writable_roots: vec![child_root.clone()],
        },
    );
    let contained_child = compile(
        vec![child_root.clone()],
        vec![],
        vec![],
        ResolvedSandbox::Unrestricted,
    );
    let broad_child = compile(
        vec![workspace],
        vec![],
        vec![],
        ResolvedSandbox::Unrestricted,
    );

    assert!(contained_child.is_subset_of(&parent));
    assert!(!broad_child.is_subset_of(&parent));
}

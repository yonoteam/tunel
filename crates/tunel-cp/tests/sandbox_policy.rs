//! The policy a resident is started under, written out line by line.
//!
//! Each line stands for one of the systemd properties residents were started
//! under before `tunel-sandbox` built the boundary:
//!
//! | systemd property                              | policy line                    |
//! |-----------------------------------------------|--------------------------------|
//! | `ProtectSystem=strict`, `ProtectHome=read-only` | the read-only pass (no line)  |
//! | `ReadWritePaths=` (mandatory)                 | `rw`                           |
//! | `ReadOnlyPaths=` (every entry `-`, optional)  | `ro?`                          |
//! | `InaccessiblePaths=` (every entry `-`)        | `hide?`, minus `/tmp`/`/var/tmp` |
//! | `PrivateTmp=yes`                              | `private-tmp`                  |
//! | `ProtectControlGroups=yes`                    | `ro-cgroup`                    |
//! | `Type=exec` / `LoadCredential=`               | `ready resident`, `credentials-*` |
//!
//! The expectation is a literal, not a second copy of the builder, so a path
//! that moves line, changes optionality or disappears fails here.

use std::path::{Path, PathBuf};
use tunel_cp::launcher::{LaunchSpec, ResidentLimits};
use tunel_cp::sandbox_policy::{resident_policy, SandboxLayout};
use tunel_sandbox::policy::{Directive, Ready};

fn spec() -> LaunchSpec {
    LaunchSpec {
        model_id: "m1".into(),
        unit: "resident-m1.service".into(),
        dir: "/srv/p".into(),
        resident_bin: "/usr/local/bin/tunel-resident".into(),
        harness_bin: "claude".into(),
        harness: proto::harness::Harness::ClaudeCode,
        adapter_socket: "/var/lib/tunel/state-cp/adapter.sock".into(),
        tunnel_socket: "/var/lib/tunel/state/cp.sock".into(),
        registry_path: "/var/lib/tunel/state-cp/registry.json".into(),
        store_dir: "/var/lib/tunel/state-cp/store".into(),
        user: "op".into(),
        home: "/home/op".into(),
        prompt: Some("go".into()),
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_policy: None,
        limits: ResidentLimits::default(),
        sandbox_bin: "/usr/local/bin/tunel-sandbox".into(),
    }
}

fn layout(s: &LaunchSpec) -> SandboxLayout {
    SandboxLayout::new(
        Path::new("/tmp/tunel-sandbox-1000-test"),
        &s.unit,
        "L",
        Path::new("/run/user/1000"),
    )
    .unwrap()
}

fn rw(p: &str) -> Directive {
    Directive::Rw {
        path: p.into(),
        optional: false,
    }
}

/// A writable line whose path may be absent: another harness's state
/// directory, which exists only where that harness has been installed.
fn rw_if_present(p: &str) -> Directive {
    Directive::Rw {
        path: p.into(),
        optional: true,
    }
}

fn ro(p: &str) -> Directive {
    Directive::Ro {
        path: p.into(),
        optional: true,
    }
}

fn hide(p: &str) -> Directive {
    Directive::Hide {
        path: p.into(),
        optional: true,
    }
}

fn private_tmp() -> Directive {
    Directive::PrivateTmp {
        tmp: PathBuf::from("/tmp/tunel-sandbox-1000-test/resident-m1.service/L/tmp"),
        var_tmp: PathBuf::from("/tmp/tunel-sandbox-1000-test/resident-m1.service/L/var-tmp"),
    }
}

#[test]
fn a_prompted_resident_gets_exactly_the_boundary_it_had_under_systemd() {
    let s = spec();
    assert_eq!(
        resident_policy(&s, &layout(&s)),
        vec![
            Directive::Ready(Ready::Resident),
            Directive::CredentialsHide("/run/user/1000/credentials".into()),
            Directive::CredentialsOwn("/run/user/1000/credentials/resident-m1.service".into()),
            rw("/srv/p"),
            rw("/home/op/.claude"),
            rw_if_present("/home/op/.codex"),
            ro("/home/op/.claude/settings.json"),
            ro("/home/op/.claude/hooks"),
            ro("/home/op/.claude/plugins"),
            ro("/home/op/.codex/plugins"),
            ro("/home/op/.codex/rules"),
            ro("/home/op/.codex/skills"),
            hide("/run/tunel-updated/admin.sock"),
            hide("/run/tunel-updated/card.sock"),
            hide("/var/lib/tunel/state/cp.sock"),
            hide("/var/lib/tunel/state-cp/adapter.sock.disk-admission.lock"),
            hide("/var/lib/tunel/state-cp/adapter.sock.pid"),
            hide("/var/lib/tunel/state-cp/adapter.sock.resource-admission.lock"),
            hide("/var/lib/tunel/state-cp/registry.json"),
            hide("/var/lib/tunel/state-cp/registry.json.lock"),
            hide("/var/lib/tunel/state-cp/store"),
            hide("/var/lib/tunel-updated"),
            private_tmp(),
            Directive::RoCgroup,
        ]
    );
}

/// Without a prompt there is no credential of the unit's own to give back:
/// the whole tree stays covered. A control path under `/tmp` is already out
/// of reach behind the private tmp, so it has no line; and one inside another
/// hidden path is covered by that one.
#[test]
fn a_promptless_resident_keeps_the_whole_credential_tree_covered() {
    let mut s = spec();
    s.prompt = None;
    s.tunnel_socket = "/tmp/tunel/cp.sock".into();
    s.registry_path = "/var/lib/tunel/state-cp/store/registry.json".into();
    assert_eq!(
        resident_policy(&s, &layout(&s)),
        vec![
            Directive::Ready(Ready::Resident),
            Directive::CredentialsHide("/run/user/1000/credentials".into()),
            rw("/srv/p"),
            rw("/home/op/.claude"),
            rw_if_present("/home/op/.codex"),
            ro("/home/op/.claude/settings.json"),
            ro("/home/op/.claude/hooks"),
            ro("/home/op/.claude/plugins"),
            ro("/home/op/.codex/plugins"),
            ro("/home/op/.codex/rules"),
            ro("/home/op/.codex/skills"),
            hide("/run/tunel-updated/admin.sock"),
            hide("/run/tunel-updated/card.sock"),
            hide("/var/lib/tunel/state-cp/adapter.sock.disk-admission.lock"),
            hide("/var/lib/tunel/state-cp/adapter.sock.pid"),
            hide("/var/lib/tunel/state-cp/adapter.sock.resource-admission.lock"),
            hide("/var/lib/tunel/state-cp/store"),
            hide("/var/lib/tunel-updated"),
            private_tmp(),
            Directive::RoCgroup,
        ]
    );
}

/// Both policies are ones the sandbox accepts: rendered and read back, they
/// are the same lines.
#[test]
fn the_rendered_policy_reads_back_as_written() {
    for prompt in [Some("go".to_string()), None] {
        let mut s = spec();
        s.prompt = prompt;
        let policy = resident_policy(&s, &layout(&s));
        tunel_cp::sandbox_policy::check(&policy).unwrap();
        let text = tunel_sandbox::policy::render(&policy);
        assert_eq!(
            tunel_sandbox::policy::parse(&text).unwrap(),
            policy,
            "{text}"
        );
    }
}

/// A control path at or above the credential tree would cover the unit's own
/// credential, which the sandbox binds back by its path: refused before
/// anything starts rather than by the sandbox at start.
#[test]
fn a_hidden_path_above_the_credential_tree_is_refused() {
    let mut s = spec();
    s.tunnel_socket = "/run/user/1000".into();
    let policy = resident_policy(&s, &layout(&s));
    let err = tunel_cp::sandbox_policy::check(&policy).unwrap_err();
    assert!(err.to_string().contains("credential tree"), "{err}");
}

/// Only a line the sandbox wrote is the sandbox's: one that starts with its
/// prefix. An app's own output that merely quotes the prefix mid-line (or an
/// earlier app on the same reused unit name that printed it) is the app's,
/// and must never turn a plain failed start into the sandbox sentence.
#[test]
fn a_line_that_only_contains_the_sandbox_prefix_is_not_the_sandboxs() {
    use tunel_cp::sandbox_policy::{classify_journal, SandboxJournal};
    assert_eq!(
        classify_journal(
            "server: echoing tunel-sandbox: setgroups /proc/self/setgroups: EACCES\n\
             [app] tunel-sandbox: rw /srv/a: ENOENT\n"
        ),
        None
    );
    assert_eq!(
        classify_journal("tunel-sandbox: setgroups /proc/self/setgroups: EACCES\n"),
        Some(SandboxJournal::Namespace(
            "tunel-sandbox: setgroups /proc/self/setgroups: EACCES".into()
        ))
    );
}

/// The same rule from the other side: a Codex resident must have `~/.codex`
/// and may write `~/.claude` only where Claude Code has been installed. The
/// project stays mandatory either way.
#[test]
fn a_codex_resident_requires_its_own_state_and_not_claude_codes() {
    let mut s = spec();
    s.harness = proto::harness::Harness::Codex;
    let writable: Vec<Directive> = resident_policy(&s, &layout(&s))
        .into_iter()
        .filter(|d| matches!(d, Directive::Rw { .. }))
        .collect();
    assert_eq!(
        writable,
        vec![
            rw("/srv/p"),
            rw("/home/op/.codex"),
            rw_if_present("/home/op/.claude"),
        ]
    );
}

/// A project that is itself the other harness's state directory is still the
/// project: it must exist, so a resident is never started with its working
/// directory silently left read-only.
///
/// Mutation: drop the project exception from the optional rule. Run: the
/// project's line reads `rw?`.
#[test]
fn a_project_that_is_the_other_harness_directory_stays_mandatory() {
    let mut s = spec();
    s.dir = "/home/op/.codex".into();
    let codex: Vec<Directive> = resident_policy(&s, &layout(&s))
        .into_iter()
        .filter(|d| matches!(d, Directive::Rw { path, .. } if path == Path::new("/home/op/.codex")))
        .collect();
    assert!(!codex.is_empty());
    assert!(
        codex.iter().all(|d| *d == rw("/home/op/.codex")),
        "{codex:?}"
    );
}

#[test]
fn private_tmp_is_backed_by_the_host_tmp_filesystem() {
    let dir = scratch();
    let mut s = spec();
    s.store_dir = dir.path().to_path_buf();
    let root = tunel_cp::sandbox_policy::private_root_in(
        Path::new("/tmp"),
        unsafe { libc::geteuid() },
        &s.store_dir,
    )
    .unwrap();
    let layout = SandboxLayout::new(&root, &s.unit, "L", Path::new("/run/user/1000")).unwrap();
    let policy = resident_policy(&s, &layout);
    assert!(policy.iter().any(|line| matches!(line, Directive::PrivateTmp { tmp, var_tmp } if tmp.starts_with("/tmp") && var_tmp.starts_with("/tmp"))), "private tmp still uses store-backed state: {policy:?}");
}

fn scratch() -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/private-tmp-policy");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base.canonicalize().unwrap()).unwrap()
}

#[test]
fn canonical_store_aliases_share_a_root_and_distinct_stores_do_not() {
    use tunel_cp::sandbox_policy::private_root_in;
    let dir = scratch();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    std::os::unix::fs::symlink(&first, dir.path().join("alias")).unwrap();
    let root = private_root_in(Path::new("/tmp"), 1234, &first).unwrap();
    assert!(root.starts_with("/tmp"));
    assert_eq!(
        root.file_name().unwrap().as_encoded_bytes().len(),
        "tunel-sandbox-1234-".len() + 64
    );
    assert_eq!(
        root,
        private_root_in(Path::new("/tmp"), 1234, &dir.path().join("alias")).unwrap()
    );
    assert_ne!(
        root,
        private_root_in(Path::new("/tmp"), 1234, &second).unwrap()
    );
    assert!(private_root_in(dir.path(), 1234, &dir.path().join("missing")).is_err());
}

#[test]
fn layout_rejects_non_components_without_consulting_the_filesystem() {
    for name in ["", ".", "..", "a/b", "a/", "a/.", "/absolute"] {
        assert!(
            SandboxLayout::new(Path::new("/nonexistent/root"), name, "L", Path::new("/run"))
                .is_err(),
            "{name}"
        );
        assert!(
            SandboxLayout::new(
                Path::new("/nonexistent/root"),
                "unit",
                name,
                Path::new("/run")
            )
            .is_err(),
            "{name}"
        );
    }
    assert!(SandboxLayout::new(
        Path::new("/nonexistent/root"),
        "unit",
        "L",
        Path::new("/run")
    )
    .is_ok());
}

fn prepare(root: &Path, unit: &str, id: &str) -> anyhow::Result<SandboxLayout> {
    let layout = SandboxLayout::new(root, unit, id, Path::new("/run/user/1000"))?;
    let policy = vec![
        Directive::Ready(Ready::Resident),
        Directive::CredentialsHide(layout.credentials.clone()),
        Directive::PrivateTmp {
            tmp: layout.tmp(),
            var_tmp: layout.var_tmp(),
        },
    ];
    tunel_cp::sandbox_policy::prepare_launch_dir(&layout, &policy)?;
    Ok(layout)
}

#[test]
fn unsafe_roots_and_unit_symlinks_refuse_without_writes_or_sweep() {
    use std::os::unix::fs::PermissionsExt as _;
    use tunel_cp::sandbox_policy::*;
    let dir = scratch();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let root = private_root_in(dir.path(), unsafe { libc::geteuid() }, &store).unwrap();
    let target = dir.path().join("sentinel");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "untouched").unwrap();
    std::os::unix::fs::symlink(&target, &root).unwrap();
    assert!(prepare(&root, "unit", "L").is_err());
    sweep_launch_dirs_in(dir.path(), &store, |_| true);
    assert_eq!(
        std::fs::read_to_string(target.join("keep")).unwrap(),
        "untouched"
    );
    assert!(!target.join("unit").exists());
    // A distinct store owns the wrong-mode root; no previous root is repaired.
    let store2 = dir.path().join("store2");
    std::fs::create_dir(&store2).unwrap();
    let root2 = private_root_in(dir.path(), unsafe { libc::geteuid() }, &store2).unwrap();
    std::fs::create_dir(&root2).unwrap();
    std::fs::set_permissions(&root2, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(prepare(&root2, "unit", "L").is_err());
    assert_eq!(
        std::fs::metadata(&root2).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    std::fs::set_permissions(&root2, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&target, root2.join("unit")).unwrap();
    assert!(prepare(&root2, "unit", "L").is_err());
    sweep_launch_dirs_in(dir.path(), &store2, |_| true);
    assert!(root2
        .join("unit")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        std::fs::read_to_string(target.join("keep")).unwrap(),
        "untouched"
    );
    assert!(!private_root_metadata_valid(true, 1001, 0o700, 1000));
    assert!(!private_root_metadata_valid(false, 1000, 0o700, 1000));
    assert!(!private_root_metadata_valid(true, 1000, 0o1700, 1000));
    assert!(private_root_metadata_valid(true, 1000, 0o700, 1000));
}

#[test]
fn preparation_and_confirmed_gone_cleanup_preserve_the_other_store_and_live_legacy() {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    use tunel_cp::sandbox_policy::*;
    let dir = scratch();
    let stores = [dir.path().join("one"), dir.path().join("two")];
    for store in &stores {
        std::fs::create_dir(store).unwrap();
    }
    let roots: Vec<_> = stores
        .iter()
        .map(|s| private_root_in(dir.path(), unsafe { libc::geteuid() }, s).unwrap())
        .collect();
    let other = prepare(&roots[1], "gone", "other").unwrap();
    std::fs::write(other.tmp().join("sentinel"), "other store").unwrap();
    for unit in ["gone", "live", "unknown"] {
        let layout = prepare(&roots[0], unit, "current").unwrap();
        std::fs::write(layout.tmp().join("sentinel"), unit).unwrap();
        let legacy = stores[0].join("sandbox").join(unit).join("old");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&legacy)
            .unwrap();
        std::fs::write(legacy.join("sentinel"), unit).unwrap();
    }
    sweep_launch_dirs_in(dir.path(), &stores[0], |unit| unit == "gone");
    assert!(!roots[0].join("gone").exists());
    assert!(!stores[0].join("sandbox/gone").exists());
    for unit in ["live", "unknown"] {
        assert!(roots[0].join(unit).join("current/tmp/sentinel").exists());
        assert!(stores[0]
            .join("sandbox")
            .join(unit)
            .join("old/sentinel")
            .exists());
    }
    assert_eq!(
        std::fs::read_to_string(other.tmp().join("sentinel")).unwrap(),
        "other store"
    );
    assert_eq!(
        std::fs::metadata(&roots[0]).unwrap().permissions().mode() & 0o7777,
        0o700
    );
}

const UID: u32 = 1234;
const RULE: &str = "x /tmp/tunel-sandbox-1234-* - - - -\n";
fn accepted(text: &str) {
    tunel_cp::sandbox_policy::validate_private_tmp_config(text, UID).unwrap();
}
fn refused(text: &str) {
    assert!(
        tunel_cp::sandbox_policy::validate_private_tmp_config(text, UID).is_err(),
        "accepted {text:?}"
    );
}
#[test]
fn earlier_age0_e_suppresses_x() {
    refused(&format!("e /tmp/tunel-sandbox-1234-* - - - 0\n{RULE}"));
}
#[test]
fn uppercase_x_refused() {
    refused(&RULE.replacen('x', "X", 1));
}
#[test]
fn boot_only_x_refused() {
    refused(&RULE.replacen("x ", "x! ", 1));
}
#[test]
fn masked_absence_refused() {
    refused("# generated file masked by /dev/null\nd /tmp 1777 root root 10d\n");
}
#[test]
fn identical_plain_exclusions_accepted() {
    accepted(&format!(
        "{RULE}{RULE}x /tmp/tunel-sandbox-1234-* - - - - -\n"
    ));
}
#[test]
fn unrelated_stock_rules_accepted() {
    accepted(&format!("# stock\nd /tmp 1777 root root 10d\nx /tmp/systemd-private-* - - - -\ne /tmp/tunel-sandbox-9999-* - - - 0\n{RULE}"));
}
#[test]
fn only_systemd_whitespace_delimits_or_trims_rules() {
    accepted(" \tx\t/tmp/tunel-sandbox-1234-* \t-\t-\t-\t-\r\n");
    let mut wrongly_accepted = Vec::new();
    for (name, character) in [
        ("form-feed", '\u{000c}'),
        ("vertical-tab", '\u{000b}'),
        ("NBSP", '\u{00a0}'),
    ] {
        for (position, text) in [
            ("leading", format!("{character}{RULE}")),
            (
                "after-type",
                RULE.replacen("x ", &format!("x{character} "), 1),
            ),
            (
                "trailing",
                format!("{}{character}\n", RULE.trim_end_matches('\n')),
            ),
        ] {
            if tunel_cp::sandbox_policy::validate_private_tmp_config(&text, UID).is_ok() {
                wrongly_accepted.push(format!("{name} {position}: {text:?}"));
            }
        }
    }
    assert!(
        wrongly_accepted.is_empty(),
        "certified invalid systemd whitespace: {wrongly_accepted:#?}"
    );
}
#[test]
fn relevant_quoted_or_escaped_conflict_refused() {
    for rule in [
        r#""e" "/tmp/tunel-sandbox-1234-*" - - - 0"#,
        r"e /tmp/tunel\x2dsandbox-1234-* - - - 0",
        r"\170 /tmp/tunel-sandbox-1234-* - - - -",
        r#"x "/tmp/tunel-sandbox-1234-*" - - - -"#,
    ] {
        refused(&format!("{RULE}{rule}\n"));
    }
}
#[test]
fn malformed_namespace_rule_refused() {
    for rule in [
        "x /tmp/tunel-sandbox-1234-* - - -",
        "x /tmp/tunel-sandbox-1234-? - - - -",
        "x /tmp/tunel-sandbox-1234-* 0700 - - -",
        "x /tmp/tunel-sandbox-1234-* - - - - extra",
        "x \"/tmp/tunel-sandbox-1234-* - - - -",
    ] {
        refused(&format!("{RULE}{rule}\n"));
    }
}

fn query_script(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join("query");
    std::fs::write(
        &path,
        format!("#!/bin/sh\n[ \"$*\" = '--cat-config --no-pager' ] || exit 91\n{body}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}
#[test]
fn query_larger_than_pipe_capacity_completes() {
    let dir = scratch();
    let script = query_script(
        dir.path(),
        "exec /usr/bin/python3 -c 'import sys; sys.stdout.write(\"#\" * 131072)'",
    );
    let text = tunel_cp::sandbox_policy::read_private_tmp_config_from(&script).unwrap();
    assert_eq!(text.len(), 131072);
}
#[test]
fn query_overflow_refuses_without_truncation() {
    let dir = scratch();
    let script = query_script(
        dir.path(),
        "exec /usr/bin/python3 -c 'import sys; sys.stdout.write(\"#\" * 1048577)'",
    );
    let error = tunel_cp::sandbox_policy::read_private_tmp_config_from(&script).unwrap_err();
    assert!(error.to_string().contains("cap"), "{error:#}");
}
#[test]
fn query_timeout_and_nonzero_refuse() {
    use tunel_cp::sandbox_policy::read_private_tmp_config_from;
    let dir = scratch();
    let script = query_script(
        dir.path(),
        "exec /usr/bin/python3 -c 'import signal; signal.pause()'",
    );
    assert!(read_private_tmp_config_from(&script)
        .unwrap_err()
        .to_string()
        .contains("timed out"));
    let script = query_script(dir.path(), "echo valid-looking; exit 97");
    assert!(read_private_tmp_config_from(&script)
        .unwrap_err()
        .to_string()
        .contains("97"));
    let script = query_script(dir.path(), "printf '\\377'");
    assert!(read_private_tmp_config_from(&script).is_err());
    assert!(read_private_tmp_config_from(&dir.path().join("missing")).is_err());
}

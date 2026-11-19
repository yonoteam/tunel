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
    SandboxLayout::new(&s.store_dir, &s.unit, "L", Path::new("/run/user/1000"))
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
        tmp: PathBuf::from("/var/lib/tunel/state-cp/store/sandbox/resident-m1.service/L/tmp"),
        var_tmp: PathBuf::from(
            "/var/lib/tunel/state-cp/store/sandbox/resident-m1.service/L/var-tmp",
        ),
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

use std::path::PathBuf;
use tunel_cp::browse::{read_dir_names, resolve_within, within_root};

/// A root with `inside/` and `inside/deeper/` under it, plus an `outside/`
/// sibling to escape towards.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("inside/deeper")).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    (tmp, root)
}

#[test]
fn an_empty_request_resolves_to_the_root() {
    let (_tmp, root) = fixture();
    assert_eq!(
        resolve_within(&root, "").unwrap(),
        root.canonicalize().unwrap()
    );
}

#[test]
fn a_directory_inside_the_root_resolves() {
    let (_tmp, root) = fixture();
    let asked = root.join("inside/deeper");
    assert_eq!(
        resolve_within(&root, asked.to_str().unwrap()).unwrap(),
        asked.canonicalize().unwrap()
    );
}

#[test]
fn a_relative_path_is_refused() {
    let (_tmp, root) = fixture();
    assert!(resolve_within(&root, "inside").is_err());
}

#[test]
fn dot_dot_climbing_out_of_the_root_is_refused() {
    let (_tmp, root) = fixture();
    let asked = root.join("inside/../../outside");
    assert!(resolve_within(&root, asked.to_str().unwrap()).is_err());
}

#[test]
fn a_symlink_at_the_leaf_pointing_out_is_refused() {
    let (tmp, root) = fixture();
    let link = root.join("escape");
    std::os::unix::fs::symlink(tmp.path().join("outside"), &link).unwrap();
    assert!(resolve_within(&root, link.to_str().unwrap()).is_err());
}

#[test]
fn a_symlink_at_an_intermediate_component_pointing_out_is_refused() {
    let (tmp, root) = fixture();
    std::fs::create_dir_all(tmp.path().join("outside/child")).unwrap();
    let link = root.join("hop");
    std::os::unix::fs::symlink(tmp.path().join("outside"), &link).unwrap();
    let asked = link.join("child");
    assert!(resolve_within(&root, asked.to_str().unwrap()).is_err());
}

#[test]
fn a_non_existent_leaf_under_an_existing_parent_is_allowed() {
    let (_tmp, root) = fixture();
    let asked = root.join("inside/fresh");
    assert_eq!(
        resolve_within(&root, asked.to_str().unwrap()).unwrap(),
        root.canonicalize().unwrap().join("inside/fresh")
    );
}

#[test]
fn a_multi_component_non_existent_tail_is_allowed() {
    let (_tmp, root) = fixture();
    let asked = root.join("foo/bar/baz");
    assert_eq!(
        resolve_within(&root, asked.to_str().unwrap()).unwrap(),
        root.canonicalize().unwrap().join("foo/bar/baz")
    );
}

/// A `..` below a component that does not exist. Nothing here is resolved by
/// the filesystem — the `..` is refused by the component scan of the requested
/// path, before any ancestor walk begins, because a path that climbs cannot be
/// judged by where its deepest existing ancestor sits.
#[test]
fn a_dot_dot_inside_a_non_existent_tail_is_refused() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/nope/../../../etc/x", root.display());
    assert!(resolve_within(&root, &asked).is_err());
}

/// A `.` is refused rather than normalised away: the rule is that a request
/// names components, and every component must be a plain name.
#[test]
fn a_dot_component_is_refused() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/inside/./deeper", root.display());
    assert!(resolve_within(&root, &asked).is_err());
}

/// A dangling symlink is *something*, not nothing. Were it treated as an
/// absent tail component, the path would come back looking contained and a
/// later `create_dir_all` would follow the link and create the target outside
/// the root.
#[test]
fn a_dangling_symlink_pointing_out_of_the_root_is_refused() {
    let (tmp, root) = fixture();
    let link = root.join("dangle");
    std::os::unix::fs::symlink(tmp.path().join("outside/not-yet"), &link).unwrap();
    let err = resolve_within(&root, link.to_str().unwrap()).unwrap_err();
    // The link is the deepest existing ancestor, so it is the canonicalisation
    // of it that refuses this, not the tail.
    assert!(
        format!("{err:#}").contains("could not be resolved"),
        "{err:#}"
    );
}

/// A trailing slash forces the kernel to resolve the link, so `lstat` on
/// `<root>/dangle/` reports the *target* as absent rather than reporting the
/// link as present. Were the slash carried into the walk, the link would be
/// filed under the non-existent tail and never canonicalised, and the returned
/// path would point at whatever the link is aimed at.
#[test]
fn a_dangling_symlink_with_a_trailing_slash_is_refused() {
    let (tmp, root) = fixture();
    let link = root.join("dangle");
    std::os::unix::fs::symlink(tmp.path().join("outside/not-yet"), &link).unwrap();
    let asked = format!("{}/", link.display());
    let err = resolve_within(&root, &asked).unwrap_err();
    assert!(
        format!("{err:#}").contains("could not be resolved"),
        "{err:#}"
    );
}

/// A doubled slash names the same place as a single one, and must resolve to it
/// rather than to some other spelling of it.
#[test]
fn a_doubled_slash_resolves_like_a_single_one() {
    let (_tmp, root) = fixture();
    let asked = format!("{}//inside", root.display());
    let plain = resolve_within(&root, root.join("inside").to_str().unwrap()).unwrap();
    assert_eq!(plain, root.canonicalize().unwrap().join("inside"));
    assert_eq!(resolve_within(&root, &asked).unwrap(), plain);
}

#[test]
fn a_trailing_slash_on_a_real_directory_resolves() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/", root.join("inside").display());
    let plain = resolve_within(&root, root.join("inside").to_str().unwrap()).unwrap();
    assert_eq!(plain, root.canonicalize().unwrap().join("inside"));
    assert_eq!(resolve_within(&root, &asked).unwrap(), plain);
}

/// Somebody typing `foo/` into the app's new-directory field should get `foo`,
/// not an error — the slash is normalised away rather than refused.
#[test]
fn a_deep_creation_with_a_trailing_slash_resolves() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/", root.join("foo/bar/baz").display());
    assert_eq!(
        resolve_within(&root, &asked).unwrap(),
        root.canonicalize().unwrap().join("foo/bar/baz")
    );
}

/// A self-referential link cannot be resolved at all, so it is refused rather
/// than counted as a non-existent name under the root.
#[test]
fn a_self_referential_symlink_is_refused() {
    let (_tmp, root) = fixture();
    let link = root.join("loop");
    std::os::unix::fs::symlink("loop", &link).unwrap();
    assert!(resolve_within(&root, link.to_str().unwrap()).is_err());
}

/// A component the process may not look behind is unknown, and unknown is not
/// absent.
#[test]
fn a_component_behind_an_unreadable_directory_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, root) = fixture();
    let locked = root.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A process that can read a mode-000 directory anyway — root, or an
    // unusual filesystem — cannot provoke the refusal this test is about.
    // Say so instead of passing: a check that never ran has shown nothing.
    let enforced = std::fs::read_dir(&locked).is_err();
    let asked = locked.join("child");
    let outcome = resolve_within(&root, asked.to_str().unwrap());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        panic!(
            "could not verify the refusal: the mode-000 directory {} was still readable by this \
             process, so nothing denied the walk (likely running as root)",
            locked.display()
        );
    }
    let err = outcome.unwrap_err();
    assert!(
        format!("{err:#}").contains("could not be examined"),
        "{err:#}"
    );
}

/// A NUL cannot reach a syscall, and a path that cannot be used must not be
/// returned as though it could.
#[test]
fn a_nul_byte_is_refused() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/a\0b", root.display());
    assert!(resolve_within(&root, &asked).is_err());
}

/// A newline is a legal directory name on Linux and a line break in a systemd
/// unit file. A path bound for `ReadWritePaths=` may not carry one.
#[test]
fn a_newline_is_refused() {
    let (_tmp, root) = fixture();
    let asked = format!("{}/a\nExecStart=/bin/sh -c evil", root.display());
    assert!(resolve_within(&root, &asked).is_err());
}

/// Containment is component-wise, not a string prefix.
#[test]
fn a_sibling_sharing_the_roots_name_as_a_prefix_is_refused() {
    let (tmp, root) = fixture();
    let sibling = tmp.path().join("root2");
    std::fs::create_dir_all(&sibling).unwrap();
    assert!(resolve_within(&root, sibling.to_str().unwrap()).is_err());
}

#[test]
fn a_missing_root_is_an_error_rather_than_a_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let absent = tmp.path().join("no-such-root");
    assert!(resolve_within(&absent, "").is_err());
}

#[test]
fn listings_hold_sorted_directories_only_and_skip_dotted_names() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("beta")).unwrap();
    std::fs::create_dir_all(d.join("alpha")).unwrap();
    std::fs::create_dir_all(d.join(".git")).unwrap();
    std::fs::write(d.join("README.md"), "x").unwrap();
    assert_eq!(read_dir_names(d, d).unwrap(), vec!["alpha", "beta"]);
}

/// A name that is not UTF-8 cannot be sent to the client and sent back
/// unchanged. Offering a lossy spelling of it would invite the client to ask
/// for a name that does not exist — and, with `create`, to make a lookalike
/// beside the real directory.
#[test]
fn a_directory_whose_name_is_not_utf8_is_not_listed() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("alpha")).unwrap();
    let bad = std::ffi::OsStr::from_bytes(b"br\xffken");
    std::fs::create_dir_all(d.join(bad)).unwrap();
    assert_eq!(read_dir_names(d, d).unwrap(), vec!["alpha"]);
}

/// A listing must offer only names `resolve_within` would go on to accept:
/// otherwise the app can show a launch target that then fails to launch. A
/// tab and a newline are both legal bytes in a directory name on Linux but
/// both refused by `resolve_within`'s control-character check; a symlink
/// pointing outside the root is refused by its containment check. A symlink
/// pointing back inside the root is fine, same as `resolve_within` finds it.
#[test]
fn a_listing_only_offers_what_resolve_within_would_accept() {
    let (tmp, root) = fixture();
    std::fs::create_dir_all(root.join("with\ttab")).unwrap();
    std::fs::create_dir_all(root.join("with\nnewline")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("outside"), root.join("linkout")).unwrap();
    std::os::unix::fs::symlink(root.join("inside"), root.join("linkin")).unwrap();
    std::fs::create_dir_all(root.join("alpha")).unwrap();
    assert_eq!(
        read_dir_names(&root, &root).unwrap(),
        vec!["alpha", "inside", "linkin"]
    );
}

/// `within_root` accepts the root itself: a directory is contained in
/// itself, and a request for an empty path resolves to exactly this.
#[test]
fn within_root_accepts_the_root_itself() {
    let (_tmp, root) = fixture();
    let root = root.canonicalize().unwrap();
    assert!(within_root(&root, &root).is_ok());
}

#[test]
fn within_root_accepts_a_directory_inside() {
    let (_tmp, root) = fixture();
    let canon_root = root.canonicalize().unwrap();
    let inside = canon_root.join("inside");
    assert!(within_root(&root, &inside).is_ok());
}

/// Containment is component-wise, not a string prefix: `<root>2` begins with
/// the text of `<root>` but is not inside it.
#[test]
fn within_root_refuses_a_sibling_sharing_the_roots_name_as_a_prefix() {
    let (tmp, root) = fixture();
    let sibling = tmp.path().join("root2");
    std::fs::create_dir_all(&sibling).unwrap();
    let sibling = sibling.canonicalize().unwrap();
    assert!(within_root(&root, &sibling).is_err());
}

#[test]
fn within_root_refuses_a_path_outside_entirely() {
    let (tmp, root) = fixture();
    let outside = tmp.path().join("outside").canonicalize().unwrap();
    assert!(within_root(&root, &outside).is_err());
}

use std::sync::Arc;
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::Registry;
use tunel_cp::testing::{self, deliver_and_settle, CpBuilder};

/// Registers a resident without starting anything. These tests are about which
/// directory a launch lands on and what the registry then holds, not about a
/// process coming up.
struct NoLaunch;

impl ResidentLauncher for NoLaunch {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// `Cp::open` opens the trace store and creates the registry's parent and
/// nothing else — it never touches the tunnel socket — so this names a path for
/// the config without binding anything. (`Cp::new`, which the daemon uses, is
/// the one that claims and binds sockets; these tests do not need it.)
fn cp_with_root(dir: &std::path::Path, root: Option<PathBuf>) -> Arc<Cp> {
    CpBuilder::new(dir)
        .browse_root(root)
        .launcher(Arc::new(NoLaunch))
        .open()
}

/// Every directory the registry holds, read directly rather than through
/// `Cp`: the registry path is a test *input* `cp_with_root` chose
/// (`CpBuilder::new`'s `registry.json` under the same directory), not
/// something `Cp` needs to describe about itself.
fn registry_dirs(dir: &std::path::Path) -> Vec<PathBuf> {
    Registry::load_or_create(&dir.join("registry.json"))
        .unwrap()
        .list()
        .into_iter()
        .map(|r| r.dir.clone())
        .collect()
}

#[test]
fn an_empty_request_lists_the_root_and_reports_no_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("alpha")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let listing = testing::list_dir(&cp, "").unwrap();
    assert_eq!(listing.path, root.canonicalize().unwrap());
    assert_eq!(listing.parent, None);
    assert_eq!(
        listing
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha"]
    );
}

/// The app draws its breadcrumb trail from wherever the server's browsable
/// root actually resolved to, rather than assuming `/` — so a listing must
/// say what that root was, not just where it currently sits.
#[test]
fn a_listing_reports_the_root_it_resolved_against() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("alpha")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let listing = testing::list_dir(&cp, "").unwrap();
    assert_eq!(listing.root, root.canonicalize().unwrap());

    let listing = testing::list_dir(&cp, root.join("alpha").to_str().unwrap()).unwrap();
    assert_eq!(listing.root, root.canonicalize().unwrap());
}

/// A resident running in the listed directory must be visible before another launch is
/// attempted there. The `sessions` field on child entries reports residents in those
/// children, so the listing must also report residents in the directory itself.
#[test]
fn a_listing_reports_how_many_residents_are_in_the_directory_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let here = root.join("here");
    std::fs::create_dir_all(&here).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let before = testing::list_dir(&cp, here.to_str().unwrap()).unwrap();
    assert_eq!(before.here_sessions, 0);

    cp.start_resident(
        &here.canonicalize().unwrap(),
        &here.join("agents/mandate.md"),
        None,
    )
    .unwrap();

    let after = testing::list_dir(&cp, here.to_str().unwrap()).unwrap();
    assert_eq!(after.here_sessions, 1);
    // Not counted among the root's own children's sessions — that would
    // double-book the same resident under both fields.
    let root_listing = testing::list_dir(&cp, "").unwrap();
    assert_eq!(root_listing.here_sessions, 0);
}

#[test]
fn a_listing_counts_only_independent_residents_and_preserves_the_existing_status_policy() {
    use proto::payload::{ExecutionKind, NativeState};
    use tunel_cp::registry::ResidentState;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let here = root.join("here");
    std::fs::create_dir_all(&here).unwrap();
    let here = here.canonicalize().unwrap();
    let registry = tmp.path().join("registry.json");
    for (id, kind, state, native_state) in [
        (
            "planner",
            ExecutionKind::Independent,
            ResidentState::Running,
            None,
        ),
        (
            "active-child",
            ExecutionKind::Native,
            ResidentState::Running,
            Some(NativeState::Running),
        ),
        (
            "ended-child",
            ExecutionKind::Native,
            ResidentState::Running,
            Some(NativeState::Completed),
        ),
        (
            "failed-child",
            ExecutionKind::Native,
            ResidentState::Running,
            Some(NativeState::Failed),
        ),
        (
            "stopped",
            ExecutionKind::Independent,
            ResidentState::Stopped,
            None,
        ),
        (
            "handed-off",
            ExecutionKind::Independent,
            ResidentState::HandedOff,
            None,
        ),
    ] {
        testing::register_resident_with(&registry, id, state, |record| {
            record.dir.clone_from(&here);
            record.execution.kind = kind;
            record.execution.native_state = native_state;
        });
    }
    let cp = cp_with_root(tmp.path(), Some(root));
    let assert_counts = |expected| {
        assert_eq!(
            testing::list_dir(&cp, here.to_str().unwrap())
                .unwrap()
                .here_sessions,
            expected
        );
        let listing = testing::list_dir(&cp, "").unwrap();
        assert_eq!(listing.here_sessions, 0);
        assert_eq!(
            listing
                .entries
                .iter()
                .find(|entry| entry.name == "here")
                .unwrap()
                .sessions,
            expected
        );
    };
    assert_counts(1);
    for (index, state) in [
        ResidentState::Starting,
        ResidentState::HandingOff,
        ResidentState::Reconfiguring,
        ResidentState::Unreachable,
    ]
    .into_iter()
    .enumerate()
    {
        testing::register_resident_in(&registry, &format!("independent-{index}"), state, &here);
        assert_counts(index + 2);
    }
}

#[test]
fn a_directory_below_the_root_reports_its_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("alpha/beta")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let asked = root.join("alpha");
    let listing = testing::list_dir(&cp, asked.to_str().unwrap()).unwrap();
    assert_eq!(listing.parent, Some(root.canonicalize().unwrap()));
}

/// A resident registered under a symlinked child's real directory must show
/// up on the linked row, not only once the device descends into it and the
/// path gets canonicalised on the way in. `here_sessions` compares against a
/// canonical path. A per-entry count that joined the name onto the listed
/// directory as a string, without resolving the link, would show the same
/// resident as 0 on the row and 1 one tap later.
#[test]
fn a_session_under_a_symlinked_child_is_counted_on_that_child_s_row() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let real = root.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    cp.start_resident(
        &real.canonicalize().unwrap(),
        &real.join("agents/mandate.md"),
        None,
    )
    .unwrap();

    let listing = testing::list_dir(&cp, "").unwrap();
    let row = listing.entries.iter().find(|e| e.name == "link").unwrap();
    assert_eq!(row.sessions, 1);
}

#[test]
fn a_directory_a_live_resident_owns_is_marked_occupied() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let taken = root.join("taken");
    std::fs::create_dir_all(&taken).unwrap();
    std::fs::create_dir_all(root.join("free")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));
    cp.start_resident(
        &taken.canonicalize().unwrap(),
        &taken.join("agents/mandate.md"),
        None,
    )
    .unwrap();

    let listing = testing::list_dir(&cp, "").unwrap();
    let taken_entry = listing.entries.iter().find(|e| e.name == "taken").unwrap();
    let free_entry = listing.entries.iter().find(|e| e.name == "free").unwrap();
    assert!(taken_entry.sessions > 0);
    assert_eq!(free_entry.sessions, 0);
}

/// A folder row that says only its name gives the operator nothing to choose
/// on. The row carries how many residents are in the directory, not only
/// whether at least one is.
#[test]
fn a_listing_entry_carries_its_mtime_and_how_many_residents_are_in_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("quiet")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let listing = testing::list_dir(&cp, "").unwrap();
    let quiet = listing.entries.iter().find(|e| e.name == "quiet").unwrap();

    assert_eq!(quiet.sessions, 0);
    assert!(quiet.modified > 0, "an existing directory has an mtime");
}

#[test]
fn listing_outside_the_root_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let outside = tmp.path().join("outside");
    assert!(testing::list_dir(&cp, outside.to_str().unwrap()).is_err());
}

#[test]
fn listing_is_refused_when_no_browse_root_is_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = cp_with_root(tmp.path(), None);
    assert!(testing::list_dir(&cp, "").is_err());
}

#[test]
fn listing_a_file_rather_than_a_directory_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let f = root.join("notes.txt");
    std::fs::write(&f, "x").unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    assert!(testing::list_dir(&cp, f.to_str().unwrap()).is_err());
}

/// `read_dir_names` skips an entry whose own *name* is not UTF-8, but a
/// UTF-8-named symlink pointing at a non-UTF-8 directory is listed — and
/// canonicalising it, which `resolve_within` does to decide containment,
/// resolves to the non-UTF-8 target. Building the wire body with
/// `serde_json::json!` panics on a non-UTF-8 `PathBuf`, so such a path must be
/// refused with an error.
#[test]
fn listing_a_symlink_to_a_non_utf8_directory_is_refused_rather_than_panicking() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let bad = std::ffi::OsStr::from_bytes(b"br\xffken");
    std::fs::create_dir_all(root.join(bad)).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(root.join(bad), &link).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let err = testing::list_dir(&cp, link.to_str().unwrap())
        .expect_err("a path that cannot be represented as UTF-8 cannot travel on the JSON wire");
    assert!(
        format!("{err:#}").to_lowercase().contains("utf-8")
            || format!("{err:#}").to_lowercase().contains("utf8"),
        "{err:#}"
    );
}

/// The same case end to end: a `browse` frame lands on a symlink whose target
/// is not valid UTF-8. A panic inside `serve_browse` would end the worker
/// thread with no `listing` sent: the worker-slot guard releases on unwind, so
/// the daemon survives, but the browse screen waits for an answer forever. A
/// `listing` carrying an `error` is published like any other refused browse.
#[test]
fn a_browse_frame_onto_a_non_utf8_symlink_target_gets_an_error_listing_not_silence() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let bad = std::ffi::OsStr::from_bytes(b"br\xffken");
    std::fs::create_dir_all(root.join(bad)).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(root.join(bad), &link).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    // `cp_with_root` builds a bare `Arc<Cp>` through `CpBuilder::open`, which
    // binds nothing, so the collector binds the same `tunnel_socket`
    // `CpBuilder::new` derives from `dir` (`dir.join("cp.sock")`) directly.
    let link_collector = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(
        &cp,
        "d1",
        proto::frame::Frame {
            v: 1,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: 0,
            kind: "browse".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "path": link.to_str().unwrap() })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    );

    let listings = link_collector.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert!(
        listings[0]["error"].as_str().is_some(),
        "a non-UTF-8 target must be refused with an error, not silently dropped: {listings:?}"
    );
}

/// A directory read runs on a worker thread over a filesystem that can be
/// slow, so two browses sent close together can be answered in either order.
/// The reply therefore has to say which request it answers, the way every
/// other round trip on this link already does — otherwise one folder's
/// message lands on another folder's screen.
#[test]
fn a_listing_echoes_the_token_the_browse_carried() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("proj")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(&cp, "d1", browse_frame(root.to_str().unwrap(), Some("b-1")));

    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert_eq!(listings[0]["nonce"], "b-1", "{listings:?}");
    // The token is echoed on a real listing, not a stub: the entries are
    // still there.
    assert_eq!(listings[0]["entries"][0]["name"], "proj", "{listings:?}");
}

/// A refusal is a sentence about a folder, shown against whichever folder the
/// screen is on, so it must carry the token as a successful listing does.
#[test]
fn a_refused_browse_echoes_the_token_too() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    let outside = tmp.path().join("outside");
    deliver_and_settle(
        &cp,
        "d1",
        browse_frame(outside.to_str().unwrap(), Some("b-2")),
    );

    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert!(listings[0]["error"].as_str().is_some(), "{listings:?}");
    assert_eq!(listings[0]["nonce"], "b-2", "{listings:?}");
}

fn refused_browse_word(case: &str, reason: &str, prose: &str) {
    let (tmp, root) = fixture();
    let requested = match case {
        "outside" => tmp.path().join("outside"),
        "file" => {
            let file = root.join("notes.txt");
            std::fs::write(&file, "notes").unwrap();
            file
        }
        _ => root.join("gone"),
    };
    let cp = cp_with_root(tmp.path(), (case != "no_root").then_some(root));
    let link = testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    let held = (case == "busy").then(|| testing::hold_all_worker_slots(&cp));
    testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "d1".into(),
            frame: browse_frame(requested.to_str().unwrap(), Some("browse-word")),
        },
    )
    .unwrap();
    drop(held);
    assert!(testing::wait_for_inbound_workers(&cp));
    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1);
    assert_eq!(listings[0]["reason"], reason);
    assert!(
        listings[0]["error"].as_str().unwrap().contains(prose),
        "{listings:?}"
    );
    assert_eq!(listings[0]["nonce"], "browse-word");
}

#[test]
fn a_listing_outside_the_root_says_outside() {
    refused_browse_word("outside", "outside", "outside the browsable root");
}

#[test]
fn a_missing_folder_says_missing() {
    refused_browse_word("missing", "missing", "is not a directory");
}

#[test]
fn a_file_says_not_a_folder() {
    refused_browse_word("file", "not_a_folder", "is not a directory");
}

#[test]
fn no_browse_root_says_not_set_up() {
    refused_browse_word(
        "no_root",
        "not_set_up",
        "no browsable root is configured on this server",
    );
}

#[test]
fn a_busy_browse_says_busy() {
    refused_browse_word(
        "busy",
        "busy",
        "the server is too busy to read a directory right now",
    );
}

/// A phone whose bundle predates the token sends a browse without one, and
/// gets an answer with none rather than an invented one to correlate against.
#[test]
fn a_browse_that_carries_no_token_is_answered_without_one() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(&cp, "d1", browse_frame(root.to_str().unwrap(), None));

    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert!(listings[0].get("nonce").is_none(), "{listings:?}");
}

/// A browse the way the phone sends one: unsigned, on the control channel,
/// carrying the path and the token its reply must echo.
fn browse_frame(path: &str, nonce: Option<&str>) -> proto::frame::Frame {
    let mut body = serde_json::json!({ "path": path });
    if let Some(n) = nonce {
        body["nonce"] = serde_json::Value::String(n.to_string());
    }
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "browse".into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn launching_into_an_existing_directory_starts_a_resident_there() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let id = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    assert_eq!(cp.record(&id).unwrap().dir, proj.canonicalize().unwrap());
}

#[test]
fn launching_records_the_conventional_mandate_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let id = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    assert_eq!(
        cp.record(&id).unwrap().mandate_path,
        proj.canonicalize().unwrap().join("agents/mandate.md")
    );
}

#[test]
fn launching_with_create_makes_a_whole_missing_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let asked = root.join("foo/bar/baz");
    let id = testing::launch_from_wire(&cp, asked.to_str().unwrap(), true).unwrap();
    assert!(asked.is_dir());
    assert_eq!(cp.record(&id).unwrap().dir, asked.canonicalize().unwrap());
}

/// The user's call, not the server's: an existing directory is a fine place to
/// launch, and the browser has already shown which names are taken.
#[test]
fn launching_with_create_onto_an_existing_directory_launches_there() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let id = testing::launch_from_wire(&cp, proj.to_str().unwrap(), true).unwrap();
    assert_eq!(cp.record(&id).unwrap().dir, proj.canonicalize().unwrap());
}

/// "Launch here" aimed at a directory that has gone away under the listing.
#[test]
fn launching_without_create_onto_a_missing_path_is_refused_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let asked = root.join("gone");
    assert!(testing::launch_from_wire(&cp, asked.to_str().unwrap(), false).is_err());
    assert!(!asked.exists());
}

#[test]
fn launching_outside_the_root_is_refused_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let outside = tmp.path().join("outside/sneaky");
    assert!(testing::launch_from_wire(&cp, outside.to_str().unwrap(), true).is_err());
    assert!(!outside.exists());
}

#[test]
fn launching_is_refused_when_no_browse_root_is_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), None);
    assert!(testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).is_err());
}

#[test]
fn launching_onto_a_directory_with_a_live_resident_creates_a_separate_row() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let first = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    let second = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        cp.record(&first).unwrap().dir,
        cp.record(&second).unwrap().dir
    );
}

/// A `launch` frame as it reaches the control plane: `tunneld` has already
/// checked the signature over the envelope, and the payload it covers is the
/// JSON string these tests vary.
///
/// Stamped with the clock when the payload names no `issued_at`, for the reason
/// `signed_frame` gives: an unstamped command is refused as stale before
/// anything reads the path, so a fixture without one would vary nothing.
fn launch_frame(payload: serde_json::Value) -> proto::frame::Frame {
    let mut payload = payload;
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("issued_at")
            .or_insert_with(|| proto::frame::now_ms().into());
    }
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "launch".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// A payload signed for something else must not be actionable as a launch.
///
/// Observed on the ack, not on the registry: the launch is carried out on a
/// worker, and `on_tunnel_message` returns before it has reached the registry,
/// so an empty registry read straight afterwards says nothing about whether the
/// action was checked.
#[test]
fn a_launch_frame_whose_signed_payload_asks_for_something_else_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(
        &cp,
        "d1",
        launch_frame(serde_json::json!({
            "action": "stop",
            "path": proj.to_str().unwrap(),
            "create": false,
            "nonce": "n1",
        })),
    );

    // Not even an ack: a payload asking for something else is not a launch this
    // server has been asked to answer, so there is nothing to answer it with.
    assert_eq!(
        link.bodies("launch_ack"),
        Vec::<serde_json::Value>::new(),
        "a payload signed for another action was carried out as a launch"
    );
    assert!(registry_dirs(tmp.path()).is_empty());
}

/// The one field that says how much of the filesystem a resident is being handed
/// must not have a default. An absent `path` read as the browsable root would be
/// the widest grant this server can make, from a field nobody filled in.
///
/// A payload with no `path` is not a launch this server can read at all, so it
/// never reaches the path interpreter. It is turned away where a payload signed
/// for another action is turned away, with the same silence: see
/// `a_launch_frame_whose_signed_payload_asks_for_something_else_starts_nothing`
/// just above.
///
/// The cost shows on screen: an ack is what clears the phone's spinner, so a
/// launch refused here is resolved by the app's own unacknowledged deadline
/// rather than by a reason it can show. No client this repository ships is
/// affected, because every launch the app sends carries `path`. The
/// neighbouring case below, an *empty* path, still reads as a path and is still
/// refused with a reason.
#[test]
fn a_launch_whose_signed_payload_omits_the_path_is_refused_and_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(
        &cp,
        "d1",
        // `create` is on, so nothing but the refusal stands between this and a
        // resident owning the whole root.
        launch_frame(serde_json::json!({
            "action": "launch",
            "create": true,
            "nonce": "n1",
        })),
    );

    assert_eq!(
        link.bodies("launch_ack"),
        Vec::<serde_json::Value>::new(),
        "a payload with no path was answered as though it had named one"
    );
    assert!(
        registry_dirs(tmp.path()).is_empty(),
        "a launch with no path in its signature started a resident somewhere"
    );
}

/// An empty path means the root to `resolve_within`, by design, because that is
/// how a browse asks where to start. A launch says where it lands or it is
/// refused.
#[test]
fn a_launch_whose_signed_payload_names_an_empty_path_is_refused_and_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );

    deliver_and_settle(
        &cp,
        "d1",
        launch_frame(serde_json::json!({
            "action": "launch",
            "path": "",
            "create": true,
            "nonce": "n2",
        })),
    );

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(acks[0]["result"], "refused", "{acks:?}");
    assert_eq!(acks[0]["reason"], "no folder chosen", "{acks:?}");
    assert!(registry_dirs(tmp.path()).is_empty());
}

/// The same rule below the wire, where any other caller would meet it.
#[test]
fn launching_with_an_empty_path_is_refused_and_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let err = testing::launch_from_wire(&cp, "", true).unwrap_err();
    assert!(
        format!("{err:#}").contains("must name a directory"),
        "{err:#}"
    );
    assert!(registry_dirs(tmp.path()).is_empty());
}

/// A resident owning a directory inside the root can leave a symlink there
/// aimed anywhere it likes, and a later launch onto that name must not follow
/// it. `resolve_within` refuses before anything is created, so `create` makes no
/// difference — which is the point: the flag decides whether a *missing*
/// directory may be made, never where.
#[test]
fn launching_onto_a_symlink_that_leaves_the_root_is_refused_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let target = tmp.path().join("outside");
    std::fs::create_dir_all(&target).unwrap();
    let link = root.join("escape");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    for create in [false, true] {
        let err = testing::launch_from_wire(&cp, link.to_str().unwrap(), create).unwrap_err();
        assert!(
            format!("{err:#}").contains("outside the browsable root"),
            "create={create}: {err:#}"
        );
    }
    assert!(
        std::fs::read_dir(&target).unwrap().next().is_none(),
        "something was created behind the link"
    );
    assert!(registry_dirs(tmp.path()).is_empty());
}

/// The same for a symlink part-way along the path, where the name being launched
/// does not exist yet: with `create` on, following the link would put a fresh
/// directory outside the root and hand a resident write access to it.
#[test]
fn launching_through_a_symlinked_component_that_leaves_the_root_is_refused_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let target = tmp.path().join("outside");
    std::fs::create_dir_all(&target).unwrap();
    let hop = root.join("hop");
    std::os::unix::fs::symlink(&target, &hop).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let asked = hop.join("fresh");
    for create in [false, true] {
        let err = testing::launch_from_wire(&cp, asked.to_str().unwrap(), create).unwrap_err();
        assert!(
            format!("{err:#}").contains("outside the browsable root"),
            "create={create}: {err:#}"
        );
    }
    assert!(!target.join("fresh").exists());
    assert!(registry_dirs(tmp.path()).is_empty());
}

/// A refusal tells the device what it asked for, never what the path turned out
/// to point at: `read_dir_names` leaves an escaping symlink out of a listing, so
/// naming its target in a refusal would hand back the one thing the listing
/// withholds. The operator still gets the whole of it, in the log.
#[test]
fn a_containment_refusal_does_not_tell_the_device_where_the_link_pointed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let target = tmp.path().join("outside/secret-place");
    std::fs::create_dir_all(&target).unwrap();
    let link = root.join("escape");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let err = format!(
        "{:#}",
        testing::launch_from_wire(&cp, link.to_str().unwrap(), false).unwrap_err()
    );
    assert!(!err.contains("secret-place"), "{err}");
    assert!(err.contains(link.to_str().unwrap()), "{err}");
}

// The acks, as the bytes a phone actually parses.
//
// A body written with `json!` at a call site states what that site sends and
// nothing about what the kind *is*. The bodies these assert on are the contract the app's own validators are written
// against, so each test names the whole shape — which fields are there, which
// are deliberately absent, and which are present carrying `null` — rather than
// probing the one field the test happens to care about. A field that quietly
// appears or disappears is exactly the drift a hand-mirrored protocol produces,
// and it reaches the operator as a screen that renders nothing.
//
// Driven through `dispatch` rather than by calling the builders: they are
// private to the crate, and what matters is the body that crossed the link, not
// the value a function returned.

/// A signed command as it reaches the control plane. `tunneld` has already
/// checked the signature over `payload`; these vary the string it covers.
///
/// A payload that names no `issued_at` is stamped with the clock here: a
/// command that says nothing about when it was signed is refused as stale by
/// both daemons, so an unstamped one never reaches this end and a fixture
/// carrying no stamp would be exercising the freshness check rather than the
/// shape it means to vary. A payload that sets the field keeps what it set.
fn signed_frame(
    kind: &str,
    model_id: Option<&str>,
    payload: serde_json::Value,
) -> proto::frame::Frame {
    let mut payload = payload;
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("issued_at")
            .or_insert_with(|| proto::frame::now_ms().into());
    }
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: model_id.map(String::from),
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// An unsigned frame the way `chat` and `browse` arrive: authenticated by the
/// Noise session, with the target on the envelope.
fn unsigned_frame(
    kind: &str,
    model_id: Option<&str>,
    body: serde_json::Value,
) -> proto::frame::Frame {
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: model_id.map(String::from),
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Every field name a body carries, sorted — including one whose value is
/// `null`, which is a different thing on this wire from a field that is not
/// there. `parent: null` is how a listing says "no way up"; an absent `parent`
/// would be an older server that never said.
fn field_names(body: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = body
        .as_object()
        .unwrap_or_else(|| panic!("a body must be an object: {body}"))
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

/// A control plane with one directory to browse and a collector standing in for
/// `tunneld`, which is what every ack test below needs and nothing more.
fn cp_and_link(tmp: &tempfile::TempDir) -> (Arc<Cp>, tunel_cp::testing::CollectedLink) {
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("proj")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    (cp, link)
}

#[test]
fn a_stop_ack_carries_the_target_the_nonce_and_the_result_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "stop",
            None,
            serde_json::json!({ "action": "stop", "model_id": "m-gone", "nonce": "n-stop" }),
        ),
    );

    let acks = link.bodies("stop_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(
        acks[0],
        serde_json::json!({ "model_id": "m-gone", "nonce": "n-stop", "result": "not-found" }),
        "{acks:?}"
    );
}

#[test]
fn a_resume_ack_carries_the_target_the_nonce_and_the_result_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "resume",
            None,
            serde_json::json!({ "action": "resume", "model_id": "m-gone", "nonce": "n-resume" }),
        ),
    );

    let acks = link.bodies("resume_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(
        acks[0],
        serde_json::json!({ "model_id": "m-gone", "nonce": "n-resume", "result": "not-found" }),
        "{acks:?}"
    );
}

#[test]
fn a_forget_ack_carries_the_target_the_nonce_and_the_result_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "forget",
            None,
            serde_json::json!({ "action": "forget", "model_id": "m-gone", "nonce": "n-forget" }),
        ),
    );

    let acks = link.bodies("forget_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(
        acks[0],
        serde_json::json!({ "model_id": "m-gone", "nonce": "n-forget", "result": "not-found" }),
        "{acks:?}"
    );
}

/// A launch that started something names it. It carries no `reason`, because
/// there was nothing to explain — and the app tells the two outcomes apart by
/// `result`, so an empty reason arriving beside `started` would be a sentence
/// with nowhere to go.
#[test]
fn a_launch_ack_that_started_a_resident_names_it_and_carries_no_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "launch",
            None,
            serde_json::json!({
                "action": "launch",
                "path": proj.to_str().unwrap(),
                "create": false,
                "nonce": "n-launch",
            }),
        ),
    );

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(field_names(&acks[0]), ["model_id", "nonce", "result"]);
    assert_eq!(acks[0]["nonce"], "n-launch", "{acks:?}");
    assert_eq!(acks[0]["result"], "started", "{acks:?}");
    let id = acks[0]["model_id"]
        .as_str()
        .expect("a started launch names the resident it started");
    assert!(
        cp.record(id).is_some(),
        "the id on the ack is not one the registry holds: {acks:?}"
    );
}

#[test]
fn a_signed_ordinary_claude_launch_persists_its_name_without_coordinator_capability() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "launch",
            None,
            serde_json::json!({
                "action": "launch",
                "path": proj.to_str().unwrap(),
                "name": "  Workspace lead  ",
                "harness": "claude-code",
                "coordinator": false,
                "nonce": "n-named-launch",
            }),
        ),
    );

    let ack = link.bodies("launch_ack").pop().unwrap();
    let id = ack["model_id"].as_str().expect("launch ack has an id");
    let record = cp.record(id).expect("the signed launch is registered");
    assert_eq!(record.name, "Workspace lead");
    assert_eq!(record.harness, proto::harness::Harness::ClaudeCode);
    assert!(!record.capabilities.coordinator);
    assert!(!record.capabilities.can_spawn);
}

#[test]
fn two_signed_top_level_launches_can_share_one_canonical_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    for (name, nonce) in [("API review", "n-first"), ("Test author", "n-second")] {
        deliver_and_settle(
            &cp,
            "d1",
            signed_frame(
                "launch",
                None,
                serde_json::json!({
                    "action": "launch",
                    "path": proj.to_str().unwrap(),
                    "name": name,
                    "nonce": nonce,
                }),
            ),
        );
    }

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 2, "both independent launches must be answered");
    assert!(
        acks.iter().all(|ack| ack["result"] == "started"),
        "{acks:?}"
    );
    let first = acks[0]["model_id"].as_str().unwrap();
    let second = acks[1]["model_id"].as_str().unwrap();
    assert_ne!(first, second);
    let first_record = cp.record(first).unwrap();
    let second_record = cp.record(second).unwrap();
    assert_eq!(first_record.dir, second_record.dir);
    assert_ne!(first_record.unit, second_record.unit);
    assert_eq!(
        first_record.origin,
        proto::payload::ResidentOrigin::Operator
    );
    assert_eq!(
        second_record.origin,
        proto::payload::ResidentOrigin::Operator
    );
}

#[test]
fn duplicate_signed_name_refuses_before_a_second_record_is_reserved() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    for nonce in ["n-first-name", "n-duplicate-name"] {
        deliver_and_settle(
            &cp,
            "d1",
            signed_frame(
                "launch",
                None,
                serde_json::json!({
                    "action": "launch",
                    "path": proj.to_str().unwrap(),
                    "name": "Unique reviewer",
                    "nonce": nonce,
                }),
            ),
        );
    }

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 2, "both launch attempts receive an ack");
    assert_eq!(acks[0]["result"], "started");
    assert_eq!(acks[1]["result"], "refused");
    assert_eq!(acks[1]["reason"], "name already in use");
    let id = acks[0]["model_id"].as_str().unwrap();
    assert_eq!(cp.record(id).unwrap().name, "Unique reviewer");
    assert!(acks[1].get("model_id").is_none());
}

#[test]
fn a_launch_from_a_phone_that_sends_no_name_is_named_after_its_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "launch",
            None,
            serde_json::json!({
                "action": "launch",
                "path": proj.to_str().unwrap(),
                "nonce": "n-old-launch",
            }),
        ),
    );

    let ack = link.bodies("launch_ack").pop().unwrap();
    let id = ack["model_id"].as_str().unwrap();
    assert_eq!(cp.record(id).unwrap().name, "proj");
}

#[test]
fn can_spawn_omitted_false_and_true_have_the_same_launch_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    for (index, field) in [None, Some(false), Some(true)].into_iter().enumerate() {
        let mut payload = serde_json::json!({
            "action": "launch",
            "path": proj.to_str().unwrap(),
            "name": format!("Resident {index}"),
            "nonce": format!("n-can-spawn-{index}"),
        });
        if let Some(value) = field {
            payload["can_spawn"] = serde_json::json!(value);
        }
        deliver_and_settle(&cp, "d1", signed_frame("launch", None, payload));
    }

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 3);
    assert!(
        acks.iter().all(|ack| ack["result"] == "started"),
        "{acks:?}"
    );
    for ack in acks {
        let record = cp.record(ack["model_id"].as_str().unwrap()).unwrap();
        assert!(!record.capabilities.can_spawn);
    }
}

/// The other half of the same kind: a refusal carries the sentence and names no
/// resident, because none exists to name.
#[test]
fn a_refused_launch_ack_carries_a_reason_and_names_no_resident() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let gone = tmp.path().join("root/gone");

    deliver_and_settle(
        &cp,
        "d1",
        signed_frame(
            "launch",
            None,
            serde_json::json!({
                "action": "launch",
                "path": gone.to_str().unwrap(),
                "create": false,
                "nonce": "n-launch",
            }),
        ),
    );

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(field_names(&acks[0]), ["nonce", "reason", "result"]);
    assert_eq!(acks[0]["result"], "refused", "{acks:?}");
    assert!(
        acks[0]["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{acks:?}"
    );
}

/// The undeliverable half of `chat_ack`. `delivered` is strictly boolean and
/// `reason` carries the sentence the app shows beside the message it could not
/// send — this is not a refusal of a malformed command, which has its own
/// record, but a report that a message the operator really typed did not land.
#[test]
fn a_chat_ack_that_could_not_be_delivered_says_so_and_why() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);

    deliver_and_settle(
        &cp,
        "d1",
        unsigned_frame(
            "chat",
            Some("m-gone"),
            serde_json::json!({ "text": "are you there", "nonce": "n-chat" }),
        ),
    );

    let acks = link.bodies("chat_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(
        field_names(&acks[0]),
        ["delivered", "model_id", "nonce", "reason"]
    );
    assert_eq!(acks[0]["model_id"], "m-gone", "{acks:?}");
    assert_eq!(acks[0]["nonce"], "n-chat", "{acks:?}");
    assert_eq!(acks[0]["delivered"], false, "{acks:?}");
    // Drawn after "Not delivered — ", so it names the session, not its id,
    // and says what to do.
    assert_eq!(
        acks[0]["reason"], "session not connected. Try again.",
        "{acks:?}"
    );
}

/// The delivered half still carries `reason`, as an explicit `null`. The app
/// reads it only when `delivered` is not `true`, so the value is never shown —
/// but the field is part of the shape the validators are written against, and
/// dropping it would be a wire change.
#[test]
fn a_delivered_chat_ack_still_carries_the_reason_field_holding_null() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");
    let id = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    // A shim the write can actually reach. Its other end is held for the
    // duration, because dropping it makes the send fail and turns this into
    // the undeliverable test above.
    let _shim = tunel_cp::testing::connect_shim(&cp, &id);

    deliver_and_settle(
        &cp,
        "d1",
        unsigned_frame(
            "chat",
            Some(&id),
            serde_json::json!({ "text": "hello", "nonce": "n-chat" }),
        ),
    );

    let acks = link.bodies("chat_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(
        field_names(&acks[0]),
        ["delivered", "model_id", "nonce", "reason"]
    );
    assert_eq!(acks[0]["delivered"], true, "{acks:?}");
    assert!(acks[0]["reason"].is_null(), "{acks:?}");
}

/// A listing that read a directory says everything the browse screen draws
/// from, and says no `error` at all — the app decides which of the two shapes
/// it has by whether `error` is there.
#[test]
fn a_listing_that_read_a_directory_carries_the_whole_browse_screen() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let root = tmp.path().join("root");

    deliver_and_settle(&cp, "d1", browse_frame(root.to_str().unwrap(), None));

    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert_eq!(
        field_names(&listings[0]),
        ["entries", "here_sessions", "parent", "path", "root"]
    );
    let canon = root.canonicalize().unwrap();
    assert_eq!(listings[0]["path"], canon.to_str().unwrap(), "{listings:?}");
    assert_eq!(listings[0]["root"], canon.to_str().unwrap(), "{listings:?}");
    // The root of the browsable tree has no way up, said as `null` rather than
    // by leaving the field out.
    assert!(listings[0]["parent"].is_null(), "{listings:?}");
    assert_eq!(listings[0]["here_sessions"], 0, "{listings:?}");
    assert_eq!(
        field_names(&listings[0]["entries"][0]),
        ["modified", "name", "sessions"]
    );
    assert_eq!(listings[0]["entries"][0]["name"], "proj", "{listings:?}");
    assert_eq!(listings[0]["entries"][0]["sessions"], 0, "{listings:?}");
    assert!(
        listings[0]["entries"][0]["modified"]
            .as_u64()
            .is_some_and(|m| m > 0),
        "{listings:?}"
    );
}

/// A listing that could not read a directory carries the sentence and leaves
/// out what it never learned. `root` and `here_sessions` are absent rather than
/// zeroed: a breadcrumb trail drawn from an invented root points somewhere the
/// operator cannot go, and `0` residents is a claim this reply cannot make.
#[test]
fn a_refused_listing_carries_an_error_and_omits_what_it_could_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    let outside = tmp.path().join("outside");

    deliver_and_settle(
        &cp,
        "d1",
        browse_frame(outside.to_str().unwrap(), Some("b-3")),
    );

    let listings = link.bodies("listing");
    assert_eq!(listings.len(), 1, "{listings:?}");
    assert_eq!(
        field_names(&listings[0]),
        ["entries", "error", "nonce", "parent", "path", "reason"]
    );
    // The path is echoed exactly as asked for, not as resolved — nothing
    // resolved it.
    assert_eq!(
        listings[0]["path"],
        outside.to_str().unwrap(),
        "{listings:?}"
    );
    assert!(listings[0]["parent"].is_null(), "{listings:?}");
    assert_eq!(
        listings[0]["entries"],
        serde_json::json!([]),
        "{listings:?}"
    );
    assert!(
        listings[0]["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{listings:?}"
    );
}

/// Directory validation refusals that the user acts on must survive trimming:
/// these say what to do next, and a flattened "refused" leaves no guidance.
#[test]
fn the_refusals_a_user_acts_on_still_reach_the_device_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("notes.txt");
    std::fs::write(&file, "x").unwrap();
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));

    let gone = root.join("gone");
    let err = format!(
        "{:#}",
        testing::launch_from_wire(&cp, gone.to_str().unwrap(), false).unwrap_err()
    );
    assert!(err.contains("does not exist"), "{err}");

    let err = format!(
        "{:#}",
        testing::launch_from_wire(&cp, file.to_str().unwrap(), false).unwrap_err()
    );
    assert!(err.contains("is not a directory"), "{err}");

    let id = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    let second = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    assert_ne!(
        second, id,
        "two residents may share one canonical directory"
    );
}

/// A launch that named no one is called after its folder, and a second one
/// into the same folder takes the next free number. The choice is made where
/// the reservation is, so two launches cannot both be given `proj`.
#[test]
fn nameless_launches_into_one_folder_are_named_after_it_and_numbered() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root));

    let first = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    let second = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap();
    assert_eq!(cp.record(&first).unwrap().name, "proj");
    assert_eq!(cp.record(&second).unwrap().name, "proj 2");
}

/// The app sends the name field trimmed, so an empty field arrives as an
/// empty string. That is no name, not a name to refuse.
#[test]
fn a_signed_launch_with_a_blank_name_is_named_after_its_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");

    for (nonce, name) in [("n-empty", ""), ("n-spaces", "   ")] {
        deliver_and_settle(
            &cp,
            "d1",
            signed_frame(
                "launch",
                None,
                serde_json::json!({
                    "action": "launch",
                    "path": proj.to_str().unwrap(),
                    "name": name,
                    "nonce": nonce,
                }),
            ),
        );
    }

    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 2, "{acks:?}");
    let names: Vec<String> = acks
        .iter()
        .map(|ack| {
            assert_eq!(ack["result"], "started", "{acks:?}");
            cp.record(ack["model_id"].as_str().unwrap()).unwrap().name
        })
        .collect();
    assert_eq!(names, ["proj", "proj 2"]);
}

/// What a refused launch tells the phone is a short clause the app draws after
/// "<name> not started: ", and the cause beneath it stays in the chain for the
/// log — the resolved path, the holder of a name.
#[test]
fn a_refused_launch_tells_the_phone_a_short_clause_and_keeps_the_cause() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), "x").unwrap();
    std::fs::create_dir_all(root.join("proj")).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
    let cp = cp_with_root(tmp.path(), Some(root.clone()));
    let at = |leaf: &str| root.join(leaf).to_str().unwrap().to_string();

    let cases = [
        (at("gone"), "folder missing", "does not exist"),
        (at("notes.txt"), "not a folder", "is not a directory"),
        (
            at("escape"),
            "That folder is outside the allowed area.",
            "outside the browsable root",
        ),
        (
            "relative/path".to_string(),
            "folder can’t be used",
            "must be absolute",
        ),
        (String::new(), "no folder chosen", "must name a directory"),
    ];
    for (asked, clause, cause) in cases {
        let err = testing::launch_from_wire(&cp, &asked, false).unwrap_err();
        assert_eq!(err.to_string(), clause, "{asked}: {err:#}");
        assert!(format!("{err:#}").contains(cause), "{asked}: {err:#}");
    }
}

/// A name somebody holds is refused in the operator's words, and a name too
/// long for the list likewise; neither starts anything.
#[test]
fn a_launch_refused_over_its_name_says_which_way_on_the_ack() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, link) = cp_and_link(&tmp);
    let proj = tmp.path().join("root/proj");
    let too_long = "n".repeat(proto::action::MAX_RESIDENT_NAME_CHARS + 1);

    for (nonce, name) in [
        ("n-first", "lead"),
        ("n-taken", "lead"),
        ("n-long", too_long.as_str()),
    ] {
        deliver_and_settle(
            &cp,
            "d1",
            signed_frame(
                "launch",
                None,
                serde_json::json!({
                    "action": "launch",
                    "path": proj.to_str().unwrap(),
                    "name": name,
                    "nonce": nonce,
                }),
            ),
        );
    }

    let acks = link.bodies("launch_ack");
    let reason = |nonce: &str| {
        let ack = acks.iter().find(|a| a["nonce"] == nonce).unwrap();
        (ack["result"].clone(), ack["reason"].clone())
    };
    assert_eq!(reason("n-first").0, "started", "{acks:?}");
    assert_eq!(
        reason("n-taken"),
        ("refused".into(), "name already in use".into()),
        "{acks:?}"
    );
    assert_eq!(
        reason("n-long"),
        ("refused".into(), "name too long".into()),
        "{acks:?}"
    );
}

/// A launcher that refuses every launch, standing in for a harness or a unit
/// that would not start.
struct RefusingLaunch;

impl ResidentLauncher for RefusingLaunch {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        anyhow::bail!("this double never launches anything")
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// A launch that fails for a reason no clause names says the harness did not
/// start, and nothing more: "try again" would be wrong for the configuration
/// failures this also covers. The cause stays in the chain.
#[test]
fn a_launch_the_harness_could_not_start_says_so_without_promising_a_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = CpBuilder::new(tmp.path())
        .browse_root(Some(root))
        .launcher(Arc::new(RefusingLaunch))
        .open();

    let err = testing::launch_from_wire(&cp, proj.to_str().unwrap(), false).unwrap_err();
    assert_eq!(err.to_string(), "harness failed to start", "{err:#}");
    assert!(
        format!("{err:#}").contains("never launches anything"),
        "{err:#}"
    );
}

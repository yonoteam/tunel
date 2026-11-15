use std::path::{Path, PathBuf};
use tunel_cp::app::manifest::{load, AppKind, ManifestError, MANIFEST_FILE};
use tunel_cp::app::ports::{Assigned, PortMap};

fn root() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    (tmp, root)
}

fn app(root: &Path, dir: &str, manifest: &str) {
    let d = root.join(dir);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(MANIFEST_FILE), manifest).unwrap();
}

fn bad(root: &Path, manifest: &str) -> String {
    app(root, "x", manifest);
    match load(root, "x") {
        Err(ManifestError::Bad(d)) => d,
        other => panic!("expected Bad, got {other:?}"),
    }
}

#[test]
fn a_folder_with_a_static_manifest_loads() {
    let (_t, root) = root();
    app(
        &root,
        "site",
        "name = \"Site\"\n[static]\nentry = \"index.html\"\n",
    );
    let spec = load(&root, "site").unwrap();
    assert_eq!(spec.name, "Site");
    assert!(spec.from_manifest);
    assert_eq!(spec.folder, root.join("site"));
    assert_eq!(
        spec.kind,
        AppKind::Static {
            entry: "index.html".into()
        }
    );
}

#[test]
fn a_folder_with_a_serve_manifest_loads() {
    let (_t, root) = root();
    app(
        &root,
        "svc",
        "name = \"Svc\"\n[serve]\ncommand = [\"python3\", \"-m\", \"http.server\"]\nwrites = [\"data\", \"made/later\"]\n",
    );
    std::fs::create_dir(root.join("svc/data")).unwrap();
    let spec = load(&root, "svc").unwrap();
    assert_eq!(
        spec.kind,
        AppKind::Serve {
            command: vec!["python3".into(), "-m".into(), "http.server".into()],
            writes: vec![root.join("svc/data"), root.join("svc/made/later")],
        }
    );
}

#[test]
fn a_bare_html_file_is_an_implicit_static_app() {
    let (_t, root) = root();
    std::fs::create_dir(root.join("pages")).unwrap();
    std::fs::write(root.join("pages/toy.html"), "<p>hi").unwrap();
    let spec = load(&root, "pages/toy.html").unwrap();
    assert_eq!(spec.name, "toy");
    assert_eq!(spec.folder, root.join("pages"));
    assert_eq!(
        spec.kind,
        AppKind::Static {
            entry: "toy.html".into()
        }
    );
    assert!(!spec.from_manifest);
}

#[test]
fn a_file_beside_a_manifest_loads_that_manifest() {
    let (_t, root) = root();
    app(
        &root,
        "site",
        "name = \"Site\"\n[static]\nentry = \"index.html\"\n",
    );
    std::fs::write(root.join("site/other.html"), "x").unwrap();
    let spec = load(&root, "site/other.html").unwrap();
    assert_eq!(spec.name, "Site");
    assert!(spec.from_manifest);
}

#[test]
fn a_nested_path_resolves_relative_to_the_root() {
    let (_t, root) = root();
    app(
        &root,
        "a/b/c",
        "name = \"C\"\n[static]\nentry = \"i.html\"\n",
    );
    assert_eq!(load(&root, "a/b/c").unwrap().folder, root.join("a/b/c"));
    assert_eq!(load(&root, "/a/b/c").unwrap().folder, root.join("a/b/c"));
}

#[test]
fn a_folder_without_a_manifest_is_not_an_app() {
    let (_t, root) = root();
    std::fs::create_dir(root.join("plain")).unwrap();
    std::fs::write(root.join("plain/notes.txt"), "x").unwrap();
    assert_eq!(load(&root, "plain"), Err(ManifestError::NotAnApp));
    assert_eq!(load(&root, "plain/notes.txt"), Err(ManifestError::NotAnApp));
    assert_eq!(load(&root, "missing"), Err(ManifestError::NotAnApp));
}

#[test]
fn a_folder_name_with_a_space_loads() {
    let (_t, root) = root();
    app(
        &root,
        "my app",
        "name = \"M\"\n[static]\nentry = \"i.html\"\n",
    );
    assert_eq!(load(&root, "my app").unwrap().folder, root.join("my app"));
}

#[test]
fn both_tables() {
    let (_t, root) = root();
    let d = bad(
        &root,
        "name=\"n\"\n[static]\nentry=\"a.html\"\n[serve]\ncommand=[\"x\"]\n",
    );
    assert!(d.contains("[static]") && d.contains("[serve]"), "{d}");
}

#[test]
fn neither_table() {
    let (_t, root) = root();
    let d = bad(&root, "name=\"n\"\n");
    assert!(d.contains("[static]") && d.contains("[serve]"), "{d}");
}

#[test]
fn writes_with_dotdot() {
    let (_t, root) = root();
    let d = bad(
        &root,
        "name=\"n\"\n[serve]\ncommand=[\"x\"]\nwrites=[\"../out\"]\n",
    );
    assert!(d.starts_with("writes: ../out"), "{d}");
}

#[test]
fn writes_absolute() {
    let (_t, root) = root();
    let d = bad(
        &root,
        "name=\"n\"\n[serve]\ncommand=[\"x\"]\nwrites=[\"/etc\"]\n",
    );
    assert!(d.starts_with("writes: /etc"), "{d}");
}

#[test]
fn writes_symlink_outside() {
    let (t, root) = root();
    std::fs::create_dir(t.path().join("elsewhere")).unwrap();
    std::fs::create_dir(root.join("x")).unwrap();
    std::os::unix::fs::symlink(t.path().join("elsewhere"), root.join("x/link")).unwrap();
    let d = bad(
        &root,
        "name=\"n\"\n[serve]\ncommand=[\"x\"]\nwrites=[\"link\"]\n",
    );
    assert_eq!(d, "writes: link leads outside the folder");
}

#[test]
fn empty_command() {
    let (_t, root) = root();
    let d = bad(&root, "name=\"n\"\n[serve]\ncommand=[]\n");
    assert!(d.starts_with("serve.command"), "{d}");
}

#[test]
fn entry_escaping_the_folder() {
    let (_t, root) = root();
    let d = bad(&root, "name=\"n\"\n[static]\nentry=\"../secret.html\"\n");
    assert!(d.starts_with("static.entry"), "{d}");
    let d = bad(&root, "name=\"n\"\n[static]\nentry=\"/etc/passwd\"\n");
    assert!(d.starts_with("static.entry"), "{d}");
}

fn map(dir: &Path) -> PortMap {
    PortMap::open(dir, 40100..=40104)
}

/// The port an implicit `.html` folder is given, with no app running.
fn port(m: &mut PortMap, folder: &str) -> Option<u16> {
    m.port_for(Path::new(folder), false, None).map(|a| a.port)
}

fn assigned(port: u16, reassigned: bool) -> Option<Assigned> {
    Some(Assigned { port, reassigned })
}

/// Fills the five-port range with implicit folders `/f0`..`/f4`, in order.
fn fill(m: &mut PortMap) {
    for i in 0..5 {
        assert_eq!(port(m, &format!("/f{i}")), Some(40100 + i));
    }
}

#[test]
fn a_folder_keeps_its_port_across_reopen_of_the_map() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    port(&mut m, "/a").unwrap();
    let b = port(&mut m, "/b").unwrap();
    drop(m);
    let mut m = map(t.path());
    assert_eq!(port(&mut m, "/b"), Some(b));
}

#[test]
fn ports_are_handed_out_lowest_first() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    assert_eq!(port(&mut m, "/a"), Some(40100));
    assert_eq!(port(&mut m, "/b"), Some(40101));
    assert_eq!(port(&mut m, "/a"), Some(40100));
}

#[test]
fn a_recorded_port_is_never_given_to_another_folder() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    port(&mut m, "/a").unwrap();
    port(&mut m, "/b").unwrap();
    drop(m);
    // A reopened map with a range whose low end is /a's port still skips it.
    let mut m = PortMap::open(t.path(), 40100..=40104);
    assert_eq!(port(&mut m, "/c"), Some(40102));
}

#[test]
fn a_v1_map_is_migrated_and_keeps_every_port() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("apps.json"),
        r#"{ "/a": 40102, "/b": 40100 }"#,
    )
    .unwrap();
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/a"), false, None),
        assigned(40102, false)
    );
    assert_eq!(
        m.port_for(Path::new("/b"), false, None),
        assigned(40100, false)
    );
    assert_eq!(port(&mut m, "/c"), Some(40101));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(t.path().join("apps.json")).unwrap())
            .unwrap();
    assert_eq!(saved["version"], 2);
    assert_eq!(saved["folders"]["/a"]["port"], 40102);
    assert_eq!(saved["folders"]["/b"]["port"], 40100);
    drop(m);
    let mut m = map(t.path());
    assert_eq!(port(&mut m, "/a"), Some(40102));
    assert_eq!(port(&mut m, "/b"), Some(40100));
}

#[test]
fn a_full_range_reclaims_the_least_recently_opened_implicit_folder() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    fill(&mut m);
    assert_eq!(
        m.port_for(Path::new("/new"), false, None),
        assigned(40100, true)
    );
    // /f0 lost its port; reopening it reclaims the next oldest, /f1's.
    assert_eq!(
        m.port_for(Path::new("/f0"), false, None),
        assigned(40101, true)
    );
    assert_eq!(port(&mut m, "/f2"), Some(40102));
}

#[test]
fn a_manifest_folder_is_never_reclaimed() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/m"), true, None),
        assigned(40100, false)
    );
    for i in 1..5 {
        assert_eq!(port(&mut m, &format!("/f{i}")), Some(40100 + i));
    }
    for i in 0..8 {
        assert_ne!(port(&mut m, &format!("/new{i}")), Some(40100));
    }
    assert_eq!(
        m.port_for(Path::new("/m"), true, None),
        assigned(40100, false)
    );
}

#[test]
fn the_running_port_is_never_reclaimed() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    fill(&mut m);
    // /f0 is the oldest, but its app is the one running.
    assert_eq!(
        m.port_for(Path::new("/new"), false, Some(40100)),
        assigned(40101, true)
    );
    assert_eq!(port(&mut m, "/f0"), Some(40100));
}

#[test]
fn a_range_of_only_manifest_folders_answers_none() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    for i in 0..5 {
        assert!(m
            .port_for(Path::new(&format!("/m{i}")), true, None)
            .is_some());
    }
    assert_eq!(m.port_for(Path::new("/extra"), false, None), None);
    assert_eq!(m.port_for(Path::new("/extra"), true, None), None);
    assert_eq!(
        m.port_for(Path::new("/m0"), true, None),
        assigned(40100, false)
    );

    // Manifest folders and the running app's port hold the range between them.
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    for i in 0..4 {
        assert!(m
            .port_for(Path::new(&format!("/m{i}")), true, None)
            .is_some());
    }
    assert_eq!(port(&mut m, "/running"), Some(40104));
    assert_eq!(m.port_for(Path::new("/extra"), false, Some(40104)), None);
}

#[test]
fn reopening_bumps_the_sequence() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    assert_eq!(port(&mut m, "/a"), Some(40100));
    assert_eq!(port(&mut m, "/b"), Some(40101));
    assert_eq!(port(&mut m, "/a"), Some(40100));
    for f in ["/c", "/d", "/e"] {
        port(&mut m, f).unwrap();
    }
    // The order survives the map being read again.
    drop(m);
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/new"), false, None),
        assigned(40101, true)
    );
    assert_eq!(port(&mut m, "/a"), Some(40100));
}

#[test]
fn a_save_failure_still_assigns() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let store = t.path().join("store");
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut m = map(&store);
    let a = port(&mut m, "/a");
    let b = port(&mut m, "/b");
    let a_again = port(&mut m, "/a");
    let saved = store.join("apps.json").exists();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!saved, "the read-only store was written to");
    assert_eq!((a, b, a_again), (Some(40100), Some(40101), Some(40100)));
}

#[test]
fn a_reclaimed_port_is_marked_reassigned_until_cleared() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    fill(&mut m);
    let new = Path::new("/new");
    assert_eq!(m.port_for(new, false, None), assigned(40100, true));
    // An open that failed leaves the mark, across a read of the map too.
    drop(m);
    let mut m = map(t.path());
    assert_eq!(m.port_for(new, false, None), assigned(40100, true));
    m.clear_reassigned(new);
    assert_eq!(m.port_for(new, false, None), assigned(40100, false));
    drop(m);
    let mut m = map(t.path());
    assert_eq!(m.port_for(new, false, None), assigned(40100, false));
}

#[test]
fn a_v1_map_marks_existing_manifest_folders_and_never_reclaims_them() {
    let (_t, root) = root();
    app(
        &root,
        "m",
        "name = \"M\"\n[static]\nentry = \"index.html\"\n",
    );
    let store = root.join("store");
    std::fs::create_dir(&store).unwrap();
    let mut v1 = serde_json::Map::new();
    v1.insert(root.join("m").display().to_string(), 40100.into());
    for i in 1..5u16 {
        v1.insert(
            root.join(format!("f{i}")).display().to_string(),
            (40100 + i).into(),
        );
    }
    std::fs::write(
        store.join("apps.json"),
        serde_json::Value::Object(v1).to_string(),
    )
    .unwrap();
    let mut m = map(&store);
    for i in 0..8 {
        let folder = root.join(format!("new{i}"));
        let got = m.port_for(&folder, false, None).map(|a| a.port);
        assert!(got.is_some());
        assert_ne!(
            got,
            Some(40100),
            "the v1 manifest folder's port was reclaimed"
        );
    }
    assert_eq!(
        m.port_for(&root.join("m"), true, None),
        assigned(40100, false)
    );
}

#[test]
fn the_manifest_bit_is_sticky() {
    let t = tempfile::tempdir().unwrap();
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/m"), true, None),
        assigned(40100, false)
    );
    // Opened once while its manifest was briefly absent.
    assert_eq!(
        m.port_for(Path::new("/m"), false, None),
        assigned(40100, false)
    );
    for i in 1..5 {
        port(&mut m, &format!("/f{i}")).unwrap();
    }
    for i in 0..8 {
        assert_ne!(port(&mut m, &format!("/new{i}")), Some(40100));
    }
}

#[test]
fn a_corrupt_map_recovers_and_still_opens() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("apps.json"), "{ not a map").unwrap();
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/a"), false, None),
        assigned(40100, true)
    );
}

#[test]
fn a_corrupt_map_never_hands_out_the_running_port() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("apps.json"), "\u{0}garbage").unwrap();
    let mut m = map(t.path());
    assert_eq!(
        m.port_for(Path::new("/new"), false, Some(40100)),
        assigned(40101, true)
    );
}

#[test]
fn writes_symlinked_parent_outside() {
    let (t, root) = root();
    std::fs::create_dir(t.path().join("elsewhere")).unwrap();
    std::fs::create_dir(root.join("x")).unwrap();
    std::os::unix::fs::symlink(t.path().join("elsewhere"), root.join("x/link")).unwrap();
    let d = bad(
        &root,
        "name=\"n\"\n[serve]\ncommand=[\"x\"]\nwrites=[\"link/new\"]\n",
    );
    assert_eq!(d, "writes: link/new leads outside the folder");
}

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tunel_updated::bundle::validate_bundle;

#[path = "common/run.rs"]
mod run;
use run::run_with_timeout;

const BINARIES: [&str; 6] = [
    "tunneld",
    "tunel-cp",
    "tunel-resident",
    "tunel-updated",
    "tunel-wg-helper",
    "tunel-sandbox",
];
const INSTALL_SCRIPTS: [&str; 6] = [
    "install-sandbox.sh",
    "install-updater.sh",
    "install-wg-helper.sh",
    "update-deploy.sh",
    "preflight-cp-peer-check.sh",
    "uninstall.sh",
];

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

/// A directory under the checkout's tmp/t/, which scripts/run.sh empties.
fn scratch() -> tempfile::TempDir {
    let parent = repo_root().join("tmp/t");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}

fn build_fake_tree(dir: &Path, with_resident: bool) {
    let bin_dir = dir.join("target/release");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in BINARIES {
        if name == "tunel-resident" && !with_resident {
            continue;
        }
        let path = bin_dir.join(name);
        let contents = if name == "tunel-cp" {
            "#!/bin/sh\n[ \"$1\" = sandbox-interface ] || exit 1\necho 1\n"
        } else {
            "#!/bin/sh\necho fake\n"
        };
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let assets_dir = dir.join("pwa/dist/assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(dir.join("pwa/dist/index.html"), b"<html>fake</html>").unwrap();
    std::fs::write(assets_dir.join("app.js"), b"console.log(1)\n").unwrap();
    std::fs::create_dir(dir.join("scratch")).unwrap();
    for source in [
        "install.sh",
        "LICENSE",
        "README.md",
        "CONTRIBUTING.md",
        "scripts",
        "deploy",
    ] {
        let mut cmd = Command::new("cp");
        cmd.arg("-R").arg(repo_root().join(source)).arg(dir);
        success(run_with_timeout(cmd, "copy release input", "killed"));
    }
    for source in [
        "docs/development.md",
        "docs/operations.md",
        "docs/security.md",
        "docs/images/tunel-home.png",
    ] {
        let destination = dir.join(source);
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::copy(repo_root().join(source), destination).unwrap();
    }
    let (public, _) = keypair(dir, "fixture");
    std::fs::copy(public, dir.join("minisign.pub")).unwrap();
    std::fs::copy(repo_root().join("get-tunel.sh"), dir.join("get-tunel.sh")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.1.0\"\n",
    )
    .unwrap();
}

fn build_bundle(dir: &Path, out: &Path, commit: &str, summary: &str) -> std::process::Output {
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("scripts/build-bundle.sh"))
        .arg(out)
        .env("BIN_DIR", dir.join("target/release"))
        .env("PWA_DIR", dir.join("pwa/dist"))
        .env("COMMIT", commit)
        .env("SUMMARY", summary)
        .env("SCRATCH_DIR", dir.join("scratch"));
    run_with_timeout(cmd, "build-bundle.sh", "killed")
}

#[test]
fn build_bundle_output_is_accepted_by_the_updater() {
    let dir = scratch();
    build_fake_tree(dir.path(), true);
    let out = dir.path().join("bundle.tar");
    let output = build_bundle(dir.path(), &out, "abc1234", "Tunel 0.1.0");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let manifest = validate_bundle(File::open(&out).unwrap()).unwrap();
    let names: Vec<&str> = manifest.targets().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, tunel_updated::bundle::ALLOWED_PREFIXES.to_vec());
    assert_eq!(manifest.claimed_commit(), Some("abc1234"));
    assert_eq!(manifest.claimed_summary(), Some("Tunel 0.1.0"));
}

#[test]
fn build_bundle_names_a_missing_binary() {
    let dir = scratch();
    build_fake_tree(dir.path(), false);
    let out = dir.path().join("bundle.tar");
    let output = build_bundle(dir.path(), &out, "abc1234", "Tunel 0.1.0");
    assert!(!output.status.success(), "missing binary must be refused");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("tunel-resident"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!out.exists(), "a missing input must not create OUT_TAR");
}

#[test]
fn build_bundle_preserves_explicitly_empty_metadata() {
    let dir = scratch();
    build_fake_tree(dir.path(), true);
    let out = dir.path().join("bundle.tar");
    let output = build_bundle(dir.path(), &out, "", "");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let manifest = validate_bundle(File::open(&out).unwrap()).unwrap();
    assert_eq!(manifest.claimed_commit(), Some(""));
    assert_eq!(manifest.claimed_summary(), Some(""));
}

fn success(output: std::process::Output) -> std::process::Output {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn release(dir: &Path, version: &str, out: &Path) -> std::process::Output {
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("scripts/release-assets.sh"))
        .arg(version)
        .arg(out)
        .env("REPO_ROOT", dir)
        .env("BIN_DIR", dir.join("target/release"))
        .env("PWA_DIR", dir.join("pwa/dist"))
        .env("COMMIT", "abc1234")
        .env("PUBKEY_FILE", dir.join("minisign.pub"));
    run_with_timeout(cmd, "release-assets.sh", "killed")
}

fn fixture() -> tempfile::TempDir {
    let dir = scratch();
    build_fake_tree(dir.path(), true);
    dir
}

fn output_names(out: &Path) -> BTreeSet<String> {
    if !out.exists() {
        return BTreeSet::new();
    }
    std::fs::read_dir(out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn files_under(dir: &Path, prefix: &str, into: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{prefix}/{}", entry.file_name().to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            files_under(&entry.path(), &name, into);
        } else {
            into.insert(name);
        }
    }
}

fn accepted_bundle(path: &Path) {
    let manifest = validate_bundle(File::open(path).unwrap()).unwrap();
    let targets: Vec<&str> = manifest.targets().iter().map(|t| t.name.as_str()).collect();
    println!("bundle {} targets: {:?}", path.display(), targets);
    assert_eq!(targets, tunel_updated::bundle::ALLOWED_PREFIXES.to_vec());
    let mut archive = tar::Archive::new(File::open(path).unwrap());
    let names: BTreeSet<String> = archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert!(names.iter().all(|name| [
        "bin/tunneld",
        "bin/tunel-cp",
        "bin/tunel-resident",
        "meta.json"
    ]
    .contains(&name.as_str())
        || name.starts_with("pwa/")));
}

#[test]
fn assets_have_the_names_and_sums_the_spec_gives() {
    let dir = fixture();
    let out = dir.path().join("fresh/output");
    success(release(dir.path(), "0.1.0", &out));
    assert_eq!(
        output_names(&out),
        [
            "tunel-v0.1.0-x86_64-linux.tar.gz",
            "tunel-v0.1.0-bundle.tar",
            "requirements.json",
            "get-tunel.sh",
            "SHA256SUMS"
        ]
        .map(str::to_owned)
        .into()
    );
    let sums = std::fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    let names: BTreeSet<&str> = sums
        .lines()
        .map(|line| line.split_once("  ").unwrap().1)
        .collect();
    assert_eq!(
        names,
        [
            "tunel-v0.1.0-x86_64-linux.tar.gz",
            "tunel-v0.1.0-bundle.tar",
            "requirements.json",
            "get-tunel.sh"
        ]
        .into()
    );
    assert_eq!(sums.lines().count(), 4);
    let mut cmd = Command::new("sha256sum");
    cmd.args(["-c", "SHA256SUMS"]).current_dir(&out);
    success(run_with_timeout(cmd, "check release sums", "killed"));
}

#[test]
fn tarball_holds_the_required_files() {
    let dir = fixture();
    std::fs::set_permissions(
        dir.path().join("scripts/uninstall.sh"),
        std::fs::Permissions::from_mode(0o770),
    )
    .unwrap();
    for binary in BINARIES {
        std::fs::set_permissions(
            dir.path().join("target/release").join(binary),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let mut cmd = Command::new("gzip");
    cmd.arg("-dc")
        .arg(out.join("tunel-v0.1.0-x86_64-linux.tar.gz"));
    let bytes = success(run_with_timeout(
        cmd,
        "decompress release tarball",
        "killed",
    ))
    .stdout;
    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut files = BTreeSet::new();
    let mut all_names = Vec::new();
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        let name = entry.path().unwrap().to_str().unwrap().to_owned();
        assert!(
            name == "tunel-0.1.0/" || name.starts_with("tunel-0.1.0/"),
            "{name}"
        );
        assert_eq!(entry.header().uid().unwrap(), 0, "{name}");
        assert_eq!(entry.header().gid().unwrap(), 0, "{name}");
        if entry.header().entry_type().is_file() {
            if BINARIES
                .iter()
                .any(|b| name == format!("tunel-0.1.0/target/release/{b}"))
            {
                assert_eq!(entry.header().mode().unwrap(), 0o755, "{name}");
            }
            if name == "tunel-0.1.0/scripts/uninstall.sh" {
                assert_eq!(entry.header().mode().unwrap(), 0o755, "{name}");
            }
            files.insert(name.clone());
        } else {
            assert!(entry.header().entry_type().is_dir(), "{name}");
        }
        all_names.push(name);
    }
    let mut sorted = all_names.clone();
    sorted.sort();
    assert_eq!(all_names, sorted);
    let mut expected = BTreeSet::new();
    for file in [
        "install.sh",
        "LICENSE",
        "README.md",
        "CONTRIBUTING.md",
        "RELEASE",
        "docs/development.md",
        "docs/operations.md",
        "docs/security.md",
        "docs/images/tunel-home.png",
    ] {
        expected.insert(format!("tunel-0.1.0/{file}"));
    }
    for binary in BINARIES {
        expected.insert(format!("tunel-0.1.0/target/release/{binary}"));
    }
    for script in INSTALL_SCRIPTS {
        expected.insert(format!("tunel-0.1.0/scripts/{script}"));
    }
    expected.insert("tunel-0.1.0/scripts/lib/config-keys.sh".to_owned());
    expected.insert("tunel-0.1.0/scripts/lib/sandbox-tmp.sh".to_owned());
    files_under(
        &dir.path().join("pwa/dist"),
        "tunel-0.1.0/pwa/dist",
        &mut expected,
    );
    files_under(
        &repo_root().join("deploy"),
        "tunel-0.1.0/deploy",
        &mut expected,
    );
    assert_eq!(files, expected);
}

#[test]
fn tarball_carries_the_release_marker() {
    let dir = fixture();
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let mut cmd = Command::new("gzip");
    cmd.arg("-dc")
        .arg(out.join("tunel-v0.1.0-x86_64-linux.tar.gz"));
    let bytes = success(run_with_timeout(
        cmd,
        "decompress release tarball",
        "killed",
    ))
    .stdout;
    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut marker = None;
    let mut library_present = false;
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().to_str().unwrap().to_owned();
        if name == "tunel-0.1.0/RELEASE" {
            let mut contents = String::new();
            entry.read_to_string(&mut contents).unwrap();
            marker = Some(contents);
        }
        if name == "tunel-0.1.0/scripts/lib/config-keys.sh" {
            library_present = entry.header().entry_type().is_file();
        }
    }
    assert_eq!(marker.as_deref(), Some("0.1.0\n"));
    assert!(
        library_present,
        "the release must ship the shared config library"
    );
}

#[test]
fn bundle_asset_is_accepted_and_carries_only_the_allowlist() {
    let dir = fixture();
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let path = out.join("tunel-v0.1.0-bundle.tar");
    accepted_bundle(&path);
    let manifest = validate_bundle(File::open(path).unwrap()).unwrap();
    assert_eq!(manifest.claimed_commit(), Some("abc1234"));
    assert_eq!(manifest.claimed_summary(), Some("Tunel 0.1.0"));
}

#[test]
fn validates_a_given_bundle_file() {
    if let Some(path) = std::env::var_os("TUNEL_TEST_ONLY_BUNDLE_FILE") {
        accepted_bundle(Path::new(&path));
    } else {
        let dir = fixture();
        let out = dir.path().join("out");
        success(release(dir.path(), "0.1.0", &out));
        accepted_bundle(&out.join("tunel-v0.1.0-bundle.tar"));
    }
}

#[test]
fn requirements_json_has_the_parts() {
    let dir = fixture();
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("requirements.json")).unwrap()).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({"schema":1,"version":"0.1.0","requires":{"sandbox_interface":1,"updater":1,"wg_helper":1,"units":2,"config":1}})
    );
    // The builder reads the levels from the binary and the desk file. They are
    // not constants in the builder.
    std::fs::write(
        dir.path().join("target/release/tunel-cp"),
        "#!/bin/sh\n[ \"$1\" = sandbox-interface ] || exit 1\necho 7\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("deploy/desk-parts.env"),
        "UPDATER=2\nWG_HELPER=3\nUNITS=4\nCONFIG=5\n",
    )
    .unwrap();
    let changed = dir.path().join("changed");
    success(release(dir.path(), "0.1.0", &changed));
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(changed.join("requirements.json")).unwrap()).unwrap();
    assert_eq!(
        doc["requires"],
        serde_json::json!({"sandbox_interface":7,"updater":2,"wg_helper":3,"units":4,"config":5})
    );
}

#[test]
fn refuses_a_version_the_workspace_does_not_carry() {
    let dir = fixture();
    for version in ["0.1.1", "0x1x0", "0.1.0-rc."] {
        let out = dir.path().join(version);
        let output = release(dir.path(), version, &out);
        assert!(!output.status.success(), "{version}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(version) && stderr.contains("0.1.0"),
            "{stderr}"
        );
        assert_eq!(stderr.lines().count(), 1);
        assert!(output_names(&out).is_empty());
    }
    let out = dir.path().join("candidate");
    success(release(dir.path(), "0.1.0-rc.2", &out));
    assert!(out.join("tunel-v0.1.0-rc.2-bundle.tar").exists());
}

#[test]
fn refuses_a_non_empty_output_directory() {
    let dir = fixture();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("old.txt"), "old").unwrap();
    let output = release(dir.path(), "0.1.0", &out);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not empty"));
    assert_eq!(output_names(&out), ["old.txt".to_owned()].into());
    assert_eq!(std::fs::read_to_string(out.join("old.txt")).unwrap(), "old");
}

#[test]
fn refuses_missing_inputs_and_a_failed_interface_without_assets() {
    let dir = fixture();
    std::fs::rename(
        dir.path().join("target/release/tunel-wg-helper"),
        dir.path().join("held-helper"),
    )
    .unwrap();
    let missing = dir.path().join("missing");
    let output = release(dir.path(), "0.1.0", &missing);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("tunel-wg-helper"));
    assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
    assert!(output_names(&missing).is_empty());
    std::fs::rename(
        dir.path().join("held-helper"),
        dir.path().join("target/release/tunel-wg-helper"),
    )
    .unwrap();
    std::fs::rename(dir.path().join("pwa/dist"), dir.path().join("held-pwa")).unwrap();
    std::fs::create_dir(dir.path().join("pwa/dist")).unwrap();
    let empty = dir.path().join("empty");
    let output = release(dir.path(), "0.1.0", &empty);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PWA_DIR"));
    assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
    assert!(output_names(&empty).is_empty());
    std::fs::write(dir.path().join("pwa/dist/index.html"), "fake").unwrap();
    std::fs::write(
        dir.path().join("target/release/tunel-cp"),
        "#!/bin/sh\necho broken >&2\nexit 2\n",
    )
    .unwrap();
    let failed = dir.path().join("failed");
    let output = release(dir.path(), "0.1.0", &failed);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("sandbox-interface"));
    assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
    assert!(output_names(&failed).is_empty());
}

fn keypair(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let public = dir.join(format!("{name}.pub"));
    let secret = dir.join(format!("{name}.key"));
    let mut cmd = Command::new("minisign");
    cmd.args(["-G", "-W", "-p"])
        .arg(&public)
        .arg("-s")
        .arg(&secret)
        .stdin(Stdio::null());
    success(run_with_timeout(
        cmd,
        "generate disposable signing key",
        "killed",
    ));
    (public, secret)
}

fn sign(out: &Path, secret: &Path, public: &Path) -> std::process::Output {
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("scripts/sign-release.sh"))
        .arg(out)
        .arg(secret)
        .arg(public)
        .stdin(Stdio::null());
    run_with_timeout(cmd, "sign-release.sh", "killed")
}

#[test]
fn signed_sums_verify_with_the_matching_key() {
    let dir = fixture();
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let (public, secret) = keypair(dir.path(), "test");
    success(sign(&out, &secret, &public));
    let mut cmd = Command::new("minisign");
    cmd.arg("-V")
        .arg("-p")
        .arg(public)
        .arg("-m")
        .arg(out.join("SHA256SUMS"));
    success(run_with_timeout(cmd, "verify release sums", "killed"));
}

#[test]
fn signature_from_another_key_is_refused() {
    let dir = fixture();
    let out = dir.path().join("out");
    success(release(dir.path(), "0.1.0", &out));
    let (_, secret) = keypair(dir.path(), "a");
    let (public, _) = keypair(dir.path(), "b");
    let output = sign(&out, &secret, &public);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains(public.to_str().unwrap()));
    assert!(!out.join("SHA256SUMS.minisig").exists());
}

#[test]
fn signing_refuses_missing_sums_and_an_existing_signature() {
    let dir = fixture();
    let out = dir.path().join("out");
    let (public, secret) = keypair(dir.path(), "test");
    let output = sign(&out, &secret, &public);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SHA256SUMS"));
    success(release(dir.path(), "0.1.0", &out));
    std::fs::write(out.join("SHA256SUMS.minisig"), "keep").unwrap();
    let output = sign(&out, &secret, &public);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already exists"));
    assert_eq!(
        std::fs::read_to_string(out.join("SHA256SUMS.minisig")).unwrap(),
        "keep"
    );
}

#[test]
fn get_tunel_asset_carries_the_given_key() {
    let dir = fixture();
    let (public, _) = keypair(dir.path(), "explicit");
    let out = dir.path().join("out");
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("scripts/release-assets.sh"))
        .arg("0.1.0")
        .arg(&out)
        .env("REPO_ROOT", dir.path())
        .env("COMMIT", "fixture")
        .env("PUBKEY_FILE", &public);
    success(run_with_timeout(cmd, "release with explicit key", "killed"));
    let script = std::fs::read_to_string(out.join("get-tunel.sh")).unwrap();
    let keyfile = std::fs::read_to_string(public).unwrap();
    let key = keyfile.lines().nth(1).unwrap();
    assert!(
        script.contains(&format!("TUNEL_MINISIGN_PUBKEY='{key}'")),
        "{script}"
    );
    assert!(!script.contains("__TUNEL_MINISIGN_PUBKEY__"));
    let mut cmd = Command::new("sha256sum");
    cmd.args(["-c", "SHA256SUMS"]).current_dir(&out);
    success(run_with_timeout(cmd, "check keyed bootstrap sum", "killed"));
}

#[test]
fn a_missing_key_file_is_refused() {
    let dir = fixture();
    std::fs::rename(dir.path().join("minisign.pub"), dir.path().join("held.pub")).unwrap();
    let out = dir.path().join("out");
    let output = release(dir.path(), "0.1.0", &out);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains(dir.path().join("minisign.pub").to_str().unwrap()));
    assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
    assert!(output_names(&out).is_empty());
}

#[test]
fn an_invalid_key_file_is_refused() {
    let dir = fixture();
    for (name, key) in [
        ("base64", "not base64!"),
        ("short", "YWJj"),
        (
            "long",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
        ),
    ] {
        std::fs::write(
            dir.path().join("minisign.pub"),
            format!("untrusted comment: fixture\n{key}\n"),
        )
        .unwrap();
        let out = dir.path().join(name);
        let output = release(dir.path(), "0.1.0", &out);
        assert!(!output.status.success(), "{name}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains(dir.path().join("minisign.pub").to_str().unwrap()));
        assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
        assert!(output_names(&out).is_empty());
    }
}

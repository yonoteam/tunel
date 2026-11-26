//! These tests exercise tmpfiles rule bytes and rollback without running a privileged
//! installer.
#[path = "common/install.rs"]
mod installer_fixture;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn library(script: &str, args: &[&Path]) -> Output {
    Command::new("bash")
        .args(["-c", script, "fixture"])
        .arg(repo().join("scripts/lib/sandbox-tmp.sh"))
        .args(args)
        .output()
        .unwrap()
}
fn success(out: Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn uid_rule_is_atomic_regular_0644_and_rollback_restores_previous_or_absence() {
    let dir = installer_fixture::scratch().unwrap();
    let dest = dir.path().join("tunel.conf");
    let backup = dir.path().join("backup");
    success(library("source \"$1\"; sandbox_tmp_rule_backup \"$2\" \"$3\" && sandbox_tmp_rule_publish \"$2\" 1234 && sandbox_tmp_rule_restore \"$2\" \"$3\" 0", &[&dest, &backup]));
    assert!(!dest.exists());
    std::fs::write(&dest, "x /tmp/previous-* - - - -\n").unwrap();
    success(library("source \"$1\"; sandbox_tmp_rule_backup \"$2\" \"$3\" && sandbox_tmp_rule_publish \"$2\" 1234", &[&dest, &backup]));
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        "x /tmp/tunel-sandbox-1234-* - - - -\n"
    );
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        "x /tmp/previous-* - - - -\n"
    );
    success(library(
        "source \"$1\"; sandbox_tmp_rule_restore \"$2\" \"$3\" 1",
        &[&dest, &backup],
    ));
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        "x /tmp/previous-* - - - -\n"
    );
    assert!(std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .all(|e| e.file_name() == "tunel.conf" || e.file_name() == "backup"));
}

#[test]
fn symlink_and_nonregular_rule_destinations_are_refused_without_writing() {
    let dir = installer_fixture::scratch().unwrap();
    let target = dir.path().join("sentinel");
    std::fs::write(&target, "keep").unwrap();
    let link = dir.path().join("link.conf");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let directory = dir.path().join("directory.conf");
    std::fs::create_dir(&directory).unwrap();
    for dest in [&link, &directory] {
        let backup = dir.path().join("backup");
        assert!(!library(
            "source \"$1\"; sandbox_tmp_rule_publish \"$2\" 1234",
            &[dest]
        )
        .status
        .success());
        assert!(!library(
            "source \"$1\"; sandbox_tmp_rule_backup \"$2\" \"$3\"",
            &[dest, &backup]
        )
        .status
        .success());
        assert!(!library(
            "source \"$1\"; sandbox_tmp_rule_restore \"$2\" \"$3\" 0",
            &[dest, &backup]
        )
        .status
        .success());
        assert!(!backup.exists());
    }
    assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
}

#[test]
fn failed_publication_keeps_the_previous_rule_and_the_sibling_is_not_configuration() {
    let dir = installer_fixture::scratch().unwrap();
    let dest = dir.path().join("tunel.conf");
    std::fs::write(&dest, "previous\n").unwrap();
    let stubs = dir.path().join("bin");
    std::fs::create_dir(&stubs).unwrap();
    installer_fixture::executable(&stubs.join("mv"), "#!/bin/sh\nexit 97\n");
    let out = Command::new("bash")
        .args([
            "-c",
            "source \"$1\"; sandbox_tmp_rule_publish \"$2\" 1234",
            "fixture",
        ])
        .arg(repo().join("scripts/lib/sandbox-tmp.sh"))
        .arg(&dest)
        .env(
            "PATH",
            format!("{}:{}", stubs.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "previous\n");
    let sibling = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("tunel.conf."))
        .unwrap();
    assert_ne!(sibling.path().extension().unwrap(), "conf");
    assert_eq!(
        std::fs::metadata(sibling.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o644
    );
}

#[test]
fn dry_run_checks_candidate_after_rule_publication_and_before_daemon_start() {
    let dir = installer_fixture::scratch().unwrap();
    let user = Command::new("id").arg("-un").output().unwrap();
    let uid = Command::new("id").arg("-u").output().unwrap();
    let out = Command::new("bash")
        .arg(repo().join("install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "0")
        .env("PREFIX", dir.path().join("prefix"))
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("OPERATOR", String::from_utf8_lossy(&user.stdout).trim())
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("TUNNELD_BIN", installer_fixture::binaries())
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let publish = text.find("would atomically publish").unwrap();
    let check = text.find("check-private-tmp").unwrap();
    assert!(publish < check);
    assert!(text.contains(&format!(
        "tunel-sandbox-{}.conf",
        String::from_utf8_lossy(&uid.stdout).trim()
    )));
    let install = std::fs::read_to_string(repo().join("scripts/install-sandbox.sh")).unwrap();
    assert!(
        install
            .find("sandbox_tmp_rule_backup \"$TMP_RULE\"")
            .unwrap()
            < install
                .find("install -m 0750 -o root -g \"$GROUP\" \"$SRC\"")
                .unwrap()
    );
    assert!(install.contains("sandbox_tmp_rule_restore \"$TMP_RULE\""));
    assert!(install.contains(
        "runuser -u \"$OPERATOR\" -- \"$CP_BIN\" check-private-tmp ||\n    restore_and_die"
    ));
}

#[test]
fn operator_candidate_access_is_checked_before_managed_installation() {
    let dir = installer_fixture::scratch().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let id_calls = root.join("id-calls");
    let runuser_args = root.join("runuser-args");
    installer_fixture::executable(
        &bin.join("dirname"),
        "#!/bin/sh\nprintf '%s\\n' \"${1%/*}\"\n",
    );
    // Make the stub fail before UID lookup, AppArmor checks, backups or managed writes even
    // if candidate access validation is bypassed. Neither real `id` nor real `runuser`
    // runs.
    installer_fixture::executable(
        &bin.join("id"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$ID_CALLS\"\ncase \"$*\" in '-u') echo 0;; 'tunel-fixture-operator') exit 0;; '-gn tunel-fixture-operator') exit 97;; *) exit 98;; esac\n",
    );
    installer_fixture::executable(
        &bin.join("runuser"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$RUNUSER_ARGS\"\nexit 1\n",
    );
    let candidate = root.join("tunel-cp");
    let sandbox = root.join("tunel-sandbox");
    for path in [&candidate, &sandbox] {
        installer_fixture::executable(path, "#!/bin/sh\nexit 91\n");
    }
    let out = Command::new("/bin/bash")
        .arg(repo().join("scripts/install-sandbox.sh"))
        .env_remove("DRY_RUN")
        .env_remove("BASH_ENV")
        .env("PATH", &bin)
        .env("TMPDIR", &root)
        .env("ID_CALLS", &id_calls)
        .env("RUNUSER_ARGS", &runuser_args)
        .env("OPERATOR", "tunel-fixture-operator")
        .env("CP_BIN", &candidate)
        .env("SRC", &sandbox)
        .env("EXPECTED_INTERFACE", "1")
        .output()
        .unwrap();
    let calls = std::fs::read_to_string(id_calls).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot run candidate tunel-cp"),
        "missing operator-access refusal: {out:?}; id calls: {calls:?}"
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("tunel-fixture-operator"));
    assert!(stderr.contains(candidate.to_str().unwrap()));
    assert!(stderr.contains("Nothing has been installed or restarted."));
    assert_eq!(calls, "-u\ntunel-fixture-operator\n");
    assert_eq!(
        std::fs::read_to_string(runuser_args).unwrap(),
        format!(
            "-u\ntunel-fixture-operator\n--\ntest\n-x\n{}\n",
            candidate.display()
        )
    );
}

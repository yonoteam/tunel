//! These tests exercise signed local downloads while recording package and privilege
//! operations.
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "common/install.rs"]
mod installer_fixture;
#[path = "../../tunel-updated/tests/common/run.rs"]
mod run;
use run::run_with_timeout;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn checked(cmd: Command, what: &str) -> Output {
    let out = run_with_timeout(cmd, what, "child did not exit");
    assert!(out.status.success(), "{what}: {out:?}");
    out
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
    checked(cmd, "disposable signing key");
    (public, secret)
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    public: PathBuf,
    secret: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = installer_fixture::scratch().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for path in ["bin", "harnesses", "downloads", "systemd"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        // A closed runtime PATH cannot discover a real harness or privileged tool.
        for tool in [
            "bash",
            "env",
            "id",
            "uname",
            "cat",
            "grep",
            "sed",
            "mkdir",
            "mktemp",
            "curl",
            "minisign",
            "sha256sum",
            "tar",
            "gzip",
            "dirname",
            "cp",
            "chmod",
            "mv",
            "install",
            "python3",
            "stat",
            "date",
            "find",
            "head",
            "tail",
            "tr",
            "cut",
        ] {
            symlink(
                Path::new("/usr/bin").join(tool),
                root.join("bin").join(tool),
            )
            .unwrap();
        }
        installer_fixture::executable(&root.join("bin/apparmor_parser"), "#!/bin/sh\nexit 0\n");
        for name in ["claude", "codex"] {
            installer_fixture::executable(
                &root.join("harnesses").join(name),
                "#!/bin/sh\nexit 0\n",
            );
        }
        fs::write(root.join("os-release"), "ID=ubuntu\nVERSION_ID=\"24.04\"\n").unwrap();
        fs::write(root.join("apparmor"), "Y\n").unwrap();
        fs::write(root.join("tty"), "").unwrap();
        for log in ["sudo.log", "apt.log"] {
            fs::write(root.join(log), "").unwrap();
        }
        let (public, secret) = keypair(&root, "release");
        let source = fs::read_to_string(repo().join("get-tunel.sh")).unwrap();
        let key = fs::read_to_string(&public)
            .unwrap()
            .lines()
            .nth(1)
            .unwrap()
            .to_owned();
        fs::write(
            root.join("bootstrap"),
            source.replace("__TUNEL_MINISIGN_PUBKEY__", &key),
        )
        .unwrap();
        installer_fixture::executable(
            &root.join("apt"),
            &format!(
                "#!/bin/bash\nprintf '%s\\0' \"$@\" >> {}\nprintf '\\n' >> {}\n",
                quote(&root.join("apt.log")),
                quote(&root.join("apt.log"))
            ),
        );
        let sudo = format!(
            r#"#!/bin/bash
set -euo pipefail
printf '%s\0' "$@" >> {log}
printf '\n' >> {log}
if [[ $1 == {apt} ]]; then
    shift
    exec {apt} "$@"
fi
if [[ $1 == env ]]; then
    shift
    inputs=()
    while [[ $# -gt 1 ]]; do
        [[ $1 == *=* ]] || exit 91
        inputs+=("$1")
        shift
    done
    # Execute only this fixture's verified download tree.
    [[ $1 == {downloads}/tmp.*/tunel-0.1.0/install.sh ]] || exit 92
    exec /usr/bin/env -i PATH={runtime} DRY_RUN=1 APPARMOR_KERNEL=1 SHARE_DIR={share} UPDATER_STORE={store} TUNEL_TEST_ONLY_MANAGER_LACKS_GROUP="${{TUNEL_TEST_ONLY_MANAGER_LACKS_GROUP:-0}}" "${{inputs[@]}}" "$1"
fi
[[ $1 == /usr/local/bin/tunneld && $2 == add-device ]] || exit 93
"#,
            log = quote(&root.join("sudo.log")),
            apt = quote(&root.join("apt")),
            downloads = quote(&root.join("downloads")),
            runtime = quote(&root.join("bin")),
            share = quote(&root.join("share")),
            store = quote(&root.join("updater-store"))
        );
        installer_fixture::executable(&root.join("sudo"), &sudo);
        Self {
            _dir: dir,
            root,
            public,
            secret,
        }
    }
    fn assets(&self) {
        let tree = self.root.join("tree");
        fs::create_dir_all(tree.join("target/release")).unwrap();
        for source in [
            "install.sh",
            "get-tunel.sh",
            "LICENSE",
            "README.md",
            "CONTRIBUTING.md",
            "scripts",
            "deploy",
            "Cargo.toml",
        ] {
            let mut cmd = Command::new("cp");
            cmd.arg("-R").arg(repo().join(source)).arg(&tree);
            checked(cmd, "copy release source");
        }
        for source in [
            "docs/development.md",
            "docs/operations.md",
            "docs/security.md",
            "docs/images/tunel-home.png",
        ] {
            let destination = tree.join(source);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(repo().join(source), destination).unwrap();
        }
        let source = Path::new(env!("CARGO_BIN_EXE_tunneld"));
        assert!(source.is_absolute());
        let source_before = fs::metadata(source).unwrap();
        let binary = installer_fixture::binaries();
        for name in [
            "tunel-cp",
            "tunel-resident",
            "tunel-updated",
            "tunel-wg-helper",
            "tunel-sandbox",
        ] {
            // Copy fixture programs without modifying the shared hard link.
            fs::copy(
                binary.parent().unwrap().join(name),
                tree.join("target/release").join(name),
            )
            .unwrap();
        }
        // Provision through the real daemon without packaging the debug ELF.
        // This behavior fixture is not a self-contained release artifact.
        let packaged = tree.join("target/release/tunneld");
        installer_fixture::executable(
            &packaged,
            &format!("#!/bin/sh\nexec {} \"$@\"\n", quote(source)),
        );
        let source_after = fs::metadata(source).unwrap();
        assert_eq!(
            (
                source_before.ino(),
                source_before.mode(),
                source_before.len()
            ),
            (source_after.ino(), source_after.mode(), source_after.len()),
            "the shared test-built binary must stay unchanged"
        );
        let forwarding = fs::metadata(&packaged).unwrap();
        assert_ne!(source_after.ino(), forwarding.ino());
        fs::create_dir_all(tree.join("pwa/dist")).unwrap();
        fs::write(tree.join("pwa/dist/index.html"), "fixture").unwrap();
        let mut cmd = Command::new("bash");
        cmd.arg(repo().join("scripts/release-assets.sh"))
            .arg("0.1.0")
            .arg(self.root.join("assets"))
            .env("REPO_ROOT", &tree)
            .env("PATH", installer_fixture::path())
            .env("PUBKEY_FILE", &self.public)
            .env("COMMIT", "fixture");
        checked(cmd, "package local assets");
        println!(
            "forwarding fixture <TempDir>/tree/target/release/tunneld: source inode={} mode={:o} bytes={} before and after, script inode={} mode={:o} bytes={}, tarball bytes={}, bundle bytes={}",
            source_after.ino(), source_after.mode() & 0o777, source_after.len(),
            forwarding.ino(), forwarding.mode() & 0o777, forwarding.len(),
            fs::metadata(self.root.join("assets/tunel-v0.1.0-x86_64-linux.tar.gz")).unwrap().len(),
            fs::metadata(self.root.join("assets/tunel-v0.1.0-bundle.tar")).unwrap().len()
        );
        self.sign(&self.secret, &self.public);
    }
    fn sign(&self, secret: &Path, public: &Path) {
        let mut cmd = Command::new("bash");
        cmd.arg(repo().join("scripts/sign-release.sh"))
            .arg(self.root.join("assets"))
            .arg(secret)
            .arg(public)
            .stdin(Stdio::null());
        checked(cmd, "sign local assets");
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new("/usr/bin/bash");
        let emitted = self.root.join("assets/get-tunel.sh");
        cmd.arg(if emitted.exists() {
            emitted
        } else {
            self.root.join("bootstrap")
        })
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                self.root.join("harnesses").display(),
                self.root.join("bin").display()
            ),
        )
        .env("HOME", &self.root)
        .env("PREFIX", self.root.join("prefix"))
        .env("TMPDIR", self.root.join("downloads"))
        .env(
            "TUNEL_RELEASE_URL",
            format!("file://{}", self.root.join("assets").display()),
        )
        .env("TUNEL_WG_ENDPOINT", "203.0.113.7:51820")
        .env("TUNEL_BROWSE_ROOT", "/work")
        .env("TUNEL_SKIP_ADD_DEVICE", "1")
        .env("TUNEL_TEST_ONLY_SUDO", self.root.join("sudo"))
        .env("TUNEL_TEST_ONLY_APT", self.root.join("apt"))
        .env("TUNEL_TEST_ONLY_OS_RELEASE", self.root.join("os-release"))
        .env("TUNEL_TEST_ONLY_ARCH", "x86_64")
        .env("TUNEL_TEST_ONLY_UID", "1000")
        .env("TUNEL_TEST_ONLY_TTY", self.root.join("absent/tty"))
        .env(
            "TUNEL_TEST_ONLY_APPARMOR_ENABLED",
            self.root.join("apparmor"),
        )
        .env("TUNEL_TEST_ONLY_SYSTEMD_DIR", self.root.join("systemd"))
        .stdin(Stdio::null());
        cmd
    }
    fn run(&self, cmd: Command) -> Output {
        let out = run_with_timeout(cmd, "get-tunel.sh", "bootstrap did not exit");
        println!(
            "output={out:?}\nsudo={:?}\napt={:?}\nprefix={:?}\ndownloads={:?}",
            self.log("sudo"),
            self.log("apt"),
            self.entries("prefix"),
            self.entries("downloads")
        );
        out
    }
    fn yes(&self) -> Output {
        let mut cmd = self.command();
        cmd.arg("--yes");
        self.run(cmd)
    }
    fn log(&self, name: &str) -> Vec<Vec<String>> {
        fs::read_to_string(self.root.join(format!("{name}.log")))
            .unwrap()
            .lines()
            .map(|line| {
                line.trim_end_matches('\0')
                    .split('\0')
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }
    fn entries(&self, name: &str) -> Vec<PathBuf> {
        fs::read_dir(self.root.join(name))
            .map(|entries| entries.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }
    fn packages(&self, times: usize) {
        let expected: Vec<Vec<String>> = [
            vec!["update"],
            vec![
                "install",
                "-y",
                "wireguard-tools",
                "nftables",
                "minisign",
                "curl",
                "python3",
                "socat",
                "apparmor",
                "bubblewrap",
            ],
        ]
        .into_iter()
        .cycle()
        .take(times * 2)
        .map(|v| v.into_iter().map(str::to_owned).collect())
        .collect();
        assert_eq!(self.log("apt"), expected);
    }
    fn refused(&self, out: Output, sentence: &str) {
        assert!(!out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.trim(), sentence, "{out:?}");
        assert!(self.log("apt").is_empty());
        assert!(self.log("sudo").is_empty());
        assert!(self.entries("downloads").is_empty());
        assert!(!self.root.join("prefix").exists());
    }
    fn installed(&self) {
        assert!(self.yes().status.success());
    }
    fn integrity_refused(&self, out: Output) {
        assert!(!out.status.success(), "{out:?}");
        assert!(!self.root.join("prefix").exists());
        assert_eq!(self.log("sudo").len(), 2, "no installer call");
        for dir in self.entries("downloads") {
            assert!(
                !dir.join("tunel-0.1.0").exists(),
                "unpacked before verification"
            );
        }
    }
}
#[test]
fn first_install_runs_install_sh_with_the_answers() {
    let f = Fixture::new();
    f.assets();
    let out = f.yes();
    assert!(out.status.success(), "{out:?}");
    f.packages(1);
    let calls = f.log("sudo");
    let args = &calls[2];
    let user = {
        let mut cmd = Command::new("id");
        cmd.arg("-un");
        checked(cmd, "operator")
    };
    assert_eq!(
        args,
        &vec![
            "env".to_owned(),
            format!("OPERATOR={}", String::from_utf8_lossy(&user.stdout).trim()),
            format!("PREFIX={}", f.root.join("prefix").display()),
            "WG_ENDPOINT=203.0.113.7:51820".to_owned(),
            "WG_ADDR=10.7.0.1".to_owned(),
            "BROWSE_ROOT=/work".to_owned(),
            "DYNDNS=0".to_owned(),
            format!("CLAUDE_BIN={}", f.root.join("harnesses/claude").display()),
            format!("CODEX_BIN={}", f.root.join("harnesses/codex").display()),
            args.last().unwrap().clone()
        ]
    );
    assert!(args.last().unwrap().ends_with("/tunel-0.1.0/install.sh"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Download directory:"));
}
#[test]
fn harness_paths_cross_sudo() {
    let f = Fixture::new();
    f.assets();
    f.installed();
    let config = fs::read_to_string(f.root.join("prefix/cp.toml")).unwrap();
    for name in ["claude", "codex"] {
        assert!(
            config.contains(&format!(
                "{name}_bin = \"{}\"",
                f.root.join("harnesses").join(name).display()
            )),
            "{config}"
        );
    }
}
#[test]
fn add_device_follows_a_first_install() {
    let f = Fixture::new();
    f.assets();
    let mut cmd = f.command();
    cmd.arg("--yes")
        .env_remove("TUNEL_SKIP_ADD_DEVICE")
        .env("TUNEL_TEST_ONLY_TTY", f.root.join("tty"));
    assert!(f.run(cmd).status.success());
    assert_eq!(
        f.log("sudo").last().unwrap(),
        &vec![
            "/usr/local/bin/tunneld".to_owned(),
            "add-device".to_owned(),
            "--config".to_owned(),
            f.root.join("prefix/tunneld.toml").display().to_string()
        ]
    );
}
#[test]
fn refuses_a_tampered_tarball() {
    let f = Fixture::new();
    f.assets();
    let tar = f.root.join("assets/tunel-v0.1.0-x86_64-linux.tar.gz");
    let mut bytes = fs::read(&tar).unwrap();
    let index = bytes.len() - 1;
    bytes[index] ^= 1;
    fs::write(tar, bytes).unwrap();
    f.integrity_refused(f.yes());
}
#[test]
fn refuses_a_signature_from_another_key() {
    let f = Fixture::new();
    f.assets();
    let (public, secret) = keypair(&f.root, "other");
    fs::rename(
        f.root.join("assets/SHA256SUMS.minisig"),
        f.root.join("original.minisig"),
    )
    .unwrap();
    f.sign(&secret, &public);
    f.integrity_refused(f.yes());
}
#[test]
fn refuses_as_root() {
    let f = Fixture::new();
    let mut c = f.command();
    c.arg("--yes").env("TUNEL_TEST_ONLY_UID", "0");
    f.refused(
        f.run(c),
        "Run get-tunel.sh as your own account, without sudo.",
    );
}
#[test]
fn refuses_another_ubuntu() {
    let f = Fixture::new();
    fs::write(
        f.root.join("os-release"),
        "ID=ubuntu\nVERSION_ID=\"22.04\"\n",
    )
    .unwrap();
    f.refused(f.yes(), "Use Ubuntu 24.04 to install Tunel.");
}
#[test]
fn refuses_arm() {
    let f = Fixture::new();
    let mut c = f.command();
    c.arg("--yes").env("TUNEL_TEST_ONLY_ARCH", "aarch64");
    f.refused(f.run(c), "Use an x86_64 computer to install Tunel.");
}
#[test]
fn refuses_without_apparmor() {
    let f = Fixture::new();
    fs::write(f.root.join("apparmor"), "N\n").unwrap();
    f.refused(
        f.yes(),
        "Enable AppArmor and restart this computer before installing Tunel.",
    );
}
#[test]
fn refuses_without_systemd() {
    let f = Fixture::new();
    let mut c = f.command();
    c.arg("--yes")
        .env("TUNEL_TEST_ONLY_SYSTEMD_DIR", f.root.join("absent"));
    f.refused(
        f.run(c),
        "Boot this computer with systemd before installing Tunel.",
    );
}
#[test]
fn refuses_the_placeholder_key() {
    let f = Fixture::new();
    let configured = f.command();
    let mut c = Command::new("/usr/bin/bash");
    c.arg(repo().join("get-tunel.sh"))
        .env_clear()
        .stdin(Stdio::null());
    for (key, value) in configured.get_envs() {
        if let Some(value) = value {
            c.env(key, value);
        }
    }
    f.refused(
        f.run(c),
        "This copy of get-tunel.sh has no release key. Download it from a release.",
    );
}
#[test]
fn a_first_install_without_a_harness_is_refused() {
    let f = Fixture::new();
    let mut c = f.command();
    c.arg("--yes").env("PATH", f.root.join("bin"));
    f.refused(
        f.run(c),
        "Install Claude Code or Codex so claude or codex is on your PATH, then run this again.",
    );
}
#[test]
fn without_a_terminal_a_first_install_names_the_yes_form() {
    let f = Fixture::new();
    f.refused(
        f.run(f.command()),
        "No terminal is available. Run get-tunel.sh --yes with TUNEL_WG_ENDPOINT set.",
    );
}
fn update(no_harness: bool) {
    let f = Fixture::new();
    f.assets();
    f.installed();
    let originals: Vec<_> = [
        "cp.toml",
        "tunneld.toml",
        "ca.crt",
        "tls.crt",
        "wg_server.key",
        "vapid.pem",
    ]
    .into_iter()
    .map(|name| (name, fs::read(f.root.join("prefix").join(name)).unwrap()))
    .collect();
    let mut c = f.command();
    c.env_remove("TUNEL_WG_ENDPOINT");
    if no_harness {
        c.env("PATH", f.root.join("bin"));
    }
    let out = f.run(c);
    assert!(out.status.success(), "{out:?}");
    f.packages(2);
    let calls = f.log("sudo");
    assert_eq!(calls[5].len(), 4);
    assert_eq!(calls[5][0], "env");
    assert!(calls[5][1].starts_with("OPERATOR="));
    assert_eq!(
        calls[5][2],
        format!("PREFIX={}", f.root.join("prefix").display())
    );
    for (name, bytes) in originals {
        assert_eq!(
            fs::read(f.root.join("prefix").join(name)).unwrap(),
            bytes,
            "{name}"
        );
    }
}
#[test]
fn an_installed_host_is_updated_without_questions() {
    update(false);
}
#[test]
fn update_needs_no_harness_on_path() {
    update(true);
}
#[test]
fn exit_10_puts_the_restart_sentence_first() {
    let f = Fixture::new();
    f.assets();
    let mut c = f.command();
    c.arg("--yes")
        .env("TUNEL_TEST_ONLY_MANAGER_LACKS_GROUP", "1")
        .env_remove("TUNEL_SKIP_ADD_DEVICE")
        .env("TUNEL_TEST_ONLY_TTY", f.root.join("tty"));
    let out = f.run(c);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let closing = stdout
        .split("== Tunel setup complete ==\n")
        .nth(1)
        .expect("bootstrap closing block");
    assert!(
        closing.starts_with("Restart this computer before launching a resident from your phone.\n"),
        "{closing}"
    );
    assert_eq!(f.log("sudo").last().unwrap()[1], "add-device");
}

#[test]
fn relative_prefix_first_install_and_pairing_keep_the_callers_directory() {
    let f = Fixture::new();
    f.assets();
    let name = "relative prefix";
    let prefix = f.root.join(name);
    assert!(!prefix.exists(), "a first install needs no existing prefix");
    let mut cmd = f.command();
    cmd.current_dir(&f.root)
        .arg("--yes")
        .env("PREFIX", name)
        .env_remove("TUNEL_SKIP_ADD_DEVICE")
        .env("TUNEL_TEST_ONLY_TTY", f.root.join("tty"));
    let out = f.run(cmd);
    assert!(out.status.success(), "{out:?}");
    for file in ["cp.toml", "tunneld.toml", "vapid_pub.txt", "installed.json"] {
        assert!(
            prefix.join(file).is_file(),
            "missing caller-selected {file}"
        );
    }
    assert!(prefix.join("state-cp").is_dir());
    let calls = f.log("sudo");
    assert_eq!(calls[2][2], format!("PREFIX={}", prefix.display()));
    assert_eq!(
        calls.last().unwrap(),
        &vec![
            "/usr/local/bin/tunneld".to_owned(),
            "add-device".to_owned(),
            "--config".to_owned(),
            prefix.join("tunneld.toml").display().to_string()
        ]
    );
    assert!(String::from_utf8_lossy(&out.stdout)
        .contains(&format!("PREFIX      = {}", prefix.display())));
    for download in f.entries("downloads") {
        assert!(
            !download.join(name).exists(),
            "installed below the download directory"
        );
    }
    f.packages(1);
}

#[test]
fn relative_prefix_update_keeps_the_same_configs_and_identity_without_questions() {
    let f = Fixture::new();
    f.assets();
    let name = "relative prefix";
    let prefix = f.root.join(name);
    // Seed the installation with an absolute prefix so a relative first-install failure
    // cannot mask the relative update case.
    let mut first = f.command();
    first.arg("--yes").env("PREFIX", &prefix);
    assert!(f.run(first).status.success());
    let originals: Vec<_> = [
        "cp.toml",
        "tunneld.toml",
        "ca.key",
        "ca.crt",
        "tls.key",
        "tls.crt",
        "wg_server.key",
        "wg_server.pub",
        "vapid.pem",
        "vapid_pub.txt",
    ]
    .into_iter()
    .map(|name| (name, fs::read(prefix.join(name)).unwrap()))
    .collect();
    let mut cmd = f.command();
    cmd.current_dir(&f.root)
        .env("PREFIX", name)
        .env_remove("TUNEL_WG_ENDPOINT")
        .env("PATH", f.root.join("bin"));
    let out = f.run(cmd);
    assert!(out.status.success(), "{out:?}");
    for (name, bytes) in originals {
        assert_eq!(fs::read(prefix.join(name)).unwrap(), bytes, "{name}");
    }
    let calls = f.log("sudo");
    assert_eq!(calls[5].len(), 4);
    assert_eq!(calls[5][0], "env");
    assert!(calls[5][1].starts_with("OPERATOR="));
    assert_eq!(calls[5][2], format!("PREFIX={}", prefix.display()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("MODE        = update"), "{stdout}");
    assert!(!stdout.contains("-- provisioning into"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "The configs were kept as they are. Change settings in {}/cp.toml and {}/tunneld.toml.",
            prefix.display(),
            prefix.display()
        )),
        "{stdout}"
    );
    for download in f.entries("downloads") {
        assert!(
            !download.join(name).exists(),
            "updated below the download directory"
        );
    }
    f.packages(2);
}

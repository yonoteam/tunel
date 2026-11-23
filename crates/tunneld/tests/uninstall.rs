//! The installed uninstaller runs only against a dry-run prefix and fake system root.

#[path = "common/install.rs"]
mod installer_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SYSTEM_UNITS: [&str; 7] = [
    "tunneld.service",
    "tunel-updated.service",
    "tunel-wg-helper.service",
    "wg0-firewall.service",
    "wg-quick@wg0.service",
    "dyndns-update.timer",
    "dyndns-update.service",
];
const BINARIES: [&str; 6] = [
    "tunneld",
    "tunel-cp",
    "tunel-resident",
    "tunel-updated",
    "tunel-wg-helper",
    "tunel-sandbox",
];
const CHILDREN: [&str; 4] = [
    "resident-first.service",
    "resident-second.service",
    "tunel-app-first.service",
    "tunel-app-second.service",
];

const STUB: &str = r##"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
root = pathlib.Path(os.environ['STUB_ROOT'])
with (root / 'actions.jsonl').open('a') as log:
    log.write(json.dumps(dict(command=name, args=args, runtime=os.environ.get('XDG_RUNTIME_DIR'), operator=os.environ.get('STUB_OPERATOR'))) + '\n')
if name == 'sudo':
    expected = json.loads((root / 'sudo-args.json').read_text())
    if args != expected:
        print('fake sudo refused an unexpected command', file=sys.stderr)
        sys.exit(91)
    sys.exit(subprocess.call(args))
if name == 'runuser':
    assert args[:1] == ['-u'] and args[2:3] == ['--'], args
    os.environ['STUB_OPERATOR'] = args[1]
    sys.exit(subprocess.call(args[3:]))
if name == 'systemctl':
    user = args[:1] == ['--user']
    if user:
        args = args[1:]
        assert os.environ['STUB_OPERATOR'] == os.environ['EXPECTED_OPERATOR']
        assert os.environ['XDG_RUNTIME_DIR'] == os.environ['EXPECTED_RUNTIME']
    state = root / ('user-state' if user else 'system-state')
    if args[0] == 'list-units':
        assert user
        for unit in sorted(state.iterdir()):
            print(unit.name + ' loaded active running fixture')
    elif args[0] == 'show':
        print('loaded' if (state / args[1]).exists() else 'not-found')
    elif args[0] in ['disable', 'stop']:
        unit = args[1]
        assert (state / unit).exists(), ('unexpected absent action', args)
        if (root / 'fail-action').exists() and args[0] == 'stop':
            print('injected service failure', file=sys.stderr)
            sys.exit(23)
        if args[0] == 'stop':
            uid = pathlib.Path(os.environ['EXPECTED_RUNTIME']).name
            assert (root / 'fs/etc/tmpfiles.d' / ('tunel-sandbox-' + uid + '.conf')).exists(), 'rule removed before stop'
            (state / unit).unlink()
    else:
        assert args == ['daemon-reload'], args
        if not user:
            for unit in (root / 'expected-system-units').read_text().splitlines():
                assert not (root / 'fs/etc/systemd/system' / unit).exists(), unit
elif name == 'nft':
    assert args in [['list', 'table', 'inet', 'tunel'], ['delete', 'table', 'inet', 'tunel']], args
    if args[0] == 'list':
        if (root / 'fail-nft').exists():
            print('Operation not permitted', file=sys.stderr)
            sys.exit(24)
        if not (root / 'tunel-table').exists():
            print('Error: No such file or directory', file=sys.stderr)
            sys.exit(1)
    else:
        (root / 'tunel-table').unlink()
elif name == 'apparmor_parser':
    assert args == ['-R', str(root / 'fs/etc/apparmor.d/tunel-sandbox')], args
    for binary in (root / 'expected-binaries').read_text().splitlines():
        assert not (root / 'fs/usr/local/bin' / binary).exists(), binary
    (root / 'fs/sys/kernel/security/apparmor/profiles').write_text('unrelated (enforce)\n')
else:
    raise AssertionError(name)
"##;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    prefix: PathBuf,
    share: PathBuf,
    fs: PathBuf,
    operator: String,
    runtime: PathBuf,
    user_unit: PathBuf,
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

impl Fixture {
    fn new() -> Self {
        Self::with_paths("prefix", "share")
    }

    fn with_paths(prefix_name: &str, share_name: &str) -> Self {
        let dir = installer_fixture::scratch().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let prefix = root.join(prefix_name);
        let share = root.join(share_name);
        let fs = root.join("fs");
        let operator = success(Command::new("id").arg("-un").output().unwrap())
            .trim()
            .to_owned();
        let uid = success(Command::new("id").arg("-u").output().unwrap());
        assert_ne!(uid.trim(), "0", "run hermetic uninstall tests unprivileged");
        let passwd = success(
            Command::new("getent")
                .args(["passwd", &operator])
                .output()
                .unwrap(),
        );
        let home = passwd.split(':').nth(5).unwrap();
        let runtime = fs.join(format!("run/user/{}", uid.trim()));
        std::fs::create_dir_all(&runtime).unwrap();
        let user_unit = fs
            .join(home.trim_start_matches('/'))
            .join(".config/systemd/user/tunel-cp.service");
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        success(
            Command::new("bash")
                .arg(repo.join("install.sh"))
                .env("DRY_RUN", "1")
                .env("PATH", installer_fixture::path())
                .env("APPARMOR_KERNEL", "1")
                .env("PREFIX", &prefix)
                .env("SHARE_DIR", &share)
                .env("UPDATER_STORE", root.join("install-updater-store"))
                .env("OPERATOR", &operator)
                .env("HOST", "10.7.0.1")
                .env("WG_ENDPOINT", "vpn.example.com:51820")
                .env("CLAUDE_BIN", "/opt/harness/claude")
                .env("CODEX_BIN", "/opt/harness/codex")
                .env("TUNNELD_BIN", installer_fixture::binaries())
                .env("SKIP_PWA_BUILD", "1")
                .output()
                .unwrap(),
        );
        for unit in SYSTEM_UNITS {
            put(&fs.join("etc/systemd/system").join(unit), "unit\n");
            put(&root.join("system-state").join(unit), "present\n");
        }
        put(
            &root.join("expected-system-units"),
            &SYSTEM_UNITS.join("\n"),
        );
        put(&root.join("expected-binaries"), &BINARIES.join("\n"));
        for unit in CHILDREN
            .into_iter()
            .chain(["tunel-cp.service", "unrelated.service"])
        {
            put(&root.join("user-state").join(unit), "present\n");
        }
        put(&user_unit, "user unit\n");
        for binary in BINARIES {
            put(&fs.join("usr/local/bin").join(binary), "binary\n");
        }
        for (path, text) in [
            ("etc/apparmor.d/tunel-sandbox", "profile\n"),
            (
                "sys/kernel/security/apparmor/profiles",
                "tunel-sandbox (enforce)\nunrelated (enforce)\n",
            ),
            ("etc/wireguard/wg0.conf", "wireguard identity\n"),
            ("var/lib/tunel-updated/identity", "updater identity\n"),
            ("etc/systemd/system/unrelated.service", "keep\n"),
            ("usr/local/bin/unrelated", "keep\n"),
            ("etc/apparmor.d/unrelated", "keep\n"),
        ] {
            put(&fs.join(path), text);
        }
        put(
            &fs.join(format!("etc/tmpfiles.d/tunel-sandbox-{}.conf", uid.trim())),
            "x /tmp/tunel-sandbox-fixture-* - - - -\n",
        );
        put(&root.join("tunel-table"), "Tunel rules\n");
        put(&root.join("unrelated-table"), "keep\n");
        put(&root.join("actions.jsonl"), "");
        std::fs::create_dir(root.join("stubs")).unwrap();
        for name in ["systemctl", "nft", "apparmor_parser", "runuser"] {
            installer_fixture::executable(&root.join("stubs").join(name), STUB);
        }
        Self {
            _dir: dir,
            root,
            prefix,
            share,
            fs,
            operator,
            runtime,
            user_unit,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = self.shell();
        cmd.arg(self.share.join("scripts/uninstall.sh"));
        cmd
    }

    fn shell(&self) -> Command {
        let mut cmd = Command::new("bash");
        cmd.env("PREFIX", &self.prefix)
            .env("SHARE_DIR", &self.share)
            .env_remove("OPERATOR")
            .env("TUNEL_TEST_ONLY_FS_ROOT", &self.fs)
            .env("TUNEL_TEST_ONLY_UID", "0")
            .env("STUB_ROOT", &self.root)
            .env("EXPECTED_OPERATOR", &self.operator)
            .env("EXPECTED_RUNTIME", &self.runtime)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root.join("stubs").display(),
                    std::env::var("PATH").unwrap()
                ),
            );
        cmd
    }

    fn events(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.root.join("actions.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn sentinels(&self) {
        for path in [
            "etc/systemd/system/unrelated.service",
            "usr/local/bin/unrelated",
            "etc/apparmor.d/unrelated",
        ] {
            assert_eq!(
                std::fs::read_to_string(self.fs.join(path)).unwrap(),
                "keep\n"
            );
        }
        assert_eq!(
            std::fs::read_to_string(self.root.join("unrelated-table")).unwrap(),
            "keep\n"
        );
        assert!(self.root.join("user-state/unrelated.service").exists());
    }
}

#[test]
fn uninstall_then_purge_both_run_to_the_end() {
    let f = Fixture::with_paths("fs/etc/tunel", "fs/usr/local/share/tunel");
    let identity = std::fs::read(f.prefix.join("ca.key")).unwrap();
    let first = success(
        f.command()
            .env_remove("PREFIX")
            .env_remove("SHARE_DIR")
            .output()
            .unwrap(),
    );
    for unit in SYSTEM_UNITS {
        assert!(
            !f.fs.join("etc/systemd/system").join(unit).exists(),
            "{unit}"
        );
    }
    assert!(!f.user_unit.exists());
    assert!(!f
        .fs
        .join(format!(
            "etc/tmpfiles.d/tunel-sandbox-{}.conf",
            f.runtime.file_name().unwrap().to_string_lossy()
        ))
        .exists());
    for binary in BINARIES {
        assert!(
            !f.fs.join("usr/local/bin").join(binary).exists(),
            "{binary}"
        );
    }
    assert!(!f.fs.join("etc/apparmor.d/tunel-sandbox").exists());
    assert_eq!(
        std::fs::read_to_string(f.fs.join("sys/kernel/security/apparmor/profiles")).unwrap(),
        "unrelated (enforce)\n"
    );
    assert_eq!(std::fs::read(f.prefix.join("ca.key")).unwrap(), identity);
    assert!(f.prefix.join("state-cp").is_dir());
    assert!(f.share.join("scripts/uninstall.sh").is_file());
    assert!(f.fs.join("etc/wireguard/wg0.conf").exists());
    assert!(f.fs.join("var/lib/tunel-updated/identity").exists());
    assert!(
        first.contains("tunneld user, tunel-link group and linger"),
        "{first}"
    );
    assert_eq!(first.lines().last().unwrap(), format!("Kept the server identity in {} and the installer in {}. To remove them too: sudo {}/scripts/uninstall.sh --purge", f.prefix.display(), f.share.display(), f.share.display()));
    let events = f.events();
    let cp_stop = events
        .iter()
        .position(|e| {
            e["command"] == "systemctl"
                && e["args"] == serde_json::json!(["--user", "stop", "tunel-cp.service"])
        })
        .unwrap();
    let firewall = events.iter().position(|e| e["command"] == "nft").unwrap();
    for unit in SYSTEM_UNITS {
        let disable = events
            .iter()
            .position(|e| {
                e["command"] == "systemctl" && e["args"] == serde_json::json!(["disable", unit])
            })
            .unwrap();
        let stop = events
            .iter()
            .position(|e| {
                e["command"] == "systemctl" && e["args"] == serde_json::json!(["stop", unit])
            })
            .unwrap();
        assert!(
            cp_stop < disable && disable < stop && stop < firewall,
            "{unit}: {events:?}"
        );
    }
    let reload = events
        .iter()
        .position(|e| {
            e["command"] == "systemctl" && e["args"] == serde_json::json!(["daemon-reload"])
        })
        .unwrap();
    let unload = events
        .iter()
        .position(|e| e["command"] == "apparmor_parser")
        .unwrap();
    assert!(reload < unload);
    let second = success(f.command().arg("--purge").output().unwrap());
    for thing in SYSTEM_UNITS.into_iter().chain(BINARIES) {
        assert!(
            second
                .lines()
                .any(|line| line.starts_with("already absent:") && line.contains(thing)),
            "missing absence for {thing}: {second}"
        );
    }
    assert!(
        second.contains("already absent: nftables table inet tunel"),
        "{second}"
    );
    assert!(
        second.contains("already absent: AppArmor profile tunel-sandbox"),
        "{second}"
    );
    assert!(
        second.contains("Uninstall complete."),
        "purge must finish after removing its own tree: {second}"
    );
    for path in [
        &f.prefix,
        &f.share,
        &f.fs.join("etc/wireguard/wg0.conf"),
        &f.fs.join("var/lib/tunel-updated"),
    ] {
        assert!(!path.exists(), "{}", path.display());
    }
    f.sentinels();
}

#[test]
fn advertised_purge_keeps_one_shot_custom_paths_with_spaces() {
    let f = Fixture::with_paths("state with spaces", "share with spaces");
    let first = success(f.command().output().unwrap());
    let last = first.lines().last().unwrap();
    let (_, advertised) = last.split_once("To remove them too: ").unwrap();
    let expected = serde_json::json!([
        "env",
        format!("PREFIX={}", f.prefix.display()),
        format!("SHARE_DIR={}", f.share.display()),
        f.share.join("scripts/uninstall.sh"),
        "--purge"
    ]);
    put(&f.root.join("sudo-args.json"), &expected.to_string());
    installer_fixture::executable(&f.root.join("stubs/sudo"), STUB);
    let second = success(
        f.shell()
            .args(["-c", advertised])
            .env_remove("PREFIX")
            .env_remove("SHARE_DIR")
            .output()
            .unwrap(),
    );
    assert!(second.contains("already absent:"), "{second}");
    assert!(second.contains("Uninstall complete."), "{second}");
    for path in [
        &f.prefix,
        &f.share,
        &f.fs.join("etc/wireguard/wg0.conf"),
        &f.fs.join("var/lib/tunel-updated"),
    ] {
        assert!(!path.exists(), "{}", path.display());
    }
    let sudo: Vec<_> = f
        .events()
        .into_iter()
        .filter(|e| e["command"] == "sudo")
        .collect();
    assert_eq!(sudo.len(), 1);
    assert_eq!(sudo[0]["args"], expected);
    f.sentinels();
}

#[test]
fn residents_stop_before_tunel_cp() {
    let f = Fixture::new();
    success(f.command().output().unwrap());
    let events = f.events();
    let stops: Vec<&str> = events
        .iter()
        .filter(|e| {
            e["command"] == "systemctl" && e["args"][0] == "--user" && e["args"][1] == "stop"
        })
        .map(|e| e["args"][2].as_str().unwrap())
        .collect();
    assert_eq!(stops.len(), CHILDREN.len() + 1, "{events:?}");
    for child in CHILDREN {
        assert!(
            stops.iter().position(|unit| *unit == child).unwrap()
                < stops
                    .iter()
                    .position(|unit| *unit == "tunel-cp.service")
                    .unwrap(),
            "{stops:?}"
        );
    }
    for event in events
        .iter()
        .filter(|e| e["command"] == "systemctl" && e["args"][0] == "--user")
    {
        assert_eq!(event["operator"], f.operator);
        assert_eq!(event["runtime"], f.runtime.to_str().unwrap());
    }
    f.sentinels();
}

#[test]
fn only_tunels_firewall_table_is_deleted() {
    let f = Fixture::new();
    success(f.command().output().unwrap());
    let nft: Vec<_> = f
        .events()
        .into_iter()
        .filter(|e| e["command"] == "nft")
        .map(|e| e["args"].clone())
        .collect();
    assert_eq!(
        nft,
        [
            serde_json::json!(["list", "table", "inet", "tunel"]),
            serde_json::json!(["delete", "table", "inet", "tunel"])
        ]
    );
    assert!(!f.root.join("tunel-table").exists());
    f.sentinels();
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
    fn walk(path: &Path, out: &mut BTreeMap<PathBuf, (u64, std::time::SystemTime)>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                walk(&entry.path(), out);
            } else {
                out.insert(entry.path(), (meta.len(), meta.modified().unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(path, &mut out);
    out
}

#[test]
fn refuses_without_root() {
    let f = Fixture::new();
    let before = snapshot(&f.root);
    let output = f
        .command()
        .env_remove("TUNEL_TEST_ONLY_UID")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("root"));
    assert!(f.events().is_empty());
    assert_eq!(snapshot(&f.root), before);
}

#[test]
fn refuses_unknown_operator_before_changes() {
    let f = Fixture::new();
    std::fs::rename(f.prefix.join("state-cp"), f.prefix.join("held-state-cp")).unwrap();
    let before = snapshot(&f.root);
    for operator in [None, Some("tunel-no-such-account"), Some("root")] {
        let mut cmd = f.command();
        cmd.env("SUDO_USER", &f.operator);
        if let Some(operator) = operator {
            cmd.env("OPERATOR", operator);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success(), "operator={operator:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("OPERATOR") && stderr.contains("sudo OPERATOR="),
            "{stderr}"
        );
        assert!(f.events().is_empty());
        assert_eq!(snapshot(&f.root), before);
    }
    success(f.command().env("OPERATOR", &f.operator).output().unwrap());
}

#[test]
fn present_resource_errors_stop_the_uninstall() {
    let f = Fixture::new();
    put(&f.root.join("fail-action"), "fail\n");
    let output = f.command().output().unwrap();
    assert_eq!(output.status.code(), Some(23));
    assert!(String::from_utf8_lossy(&output.stderr).contains("injected service failure"));
    assert!(f.user_unit.exists());
    assert!(f.fs.join("usr/local/bin/tunneld").exists());
    assert!(f.root.join("tunel-table").exists());
    let f = Fixture::new();
    put(&f.root.join("fail-nft"), "fail\n");
    let output = f.command().output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Operation not permitted"));
    assert!(f.fs.join("usr/local/bin/tunneld").exists());
    assert!(f.root.join("tunel-table").exists());
}

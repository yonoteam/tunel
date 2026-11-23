//! The real binary, started the way `tunel-cp` starts it: as the command of a
//! `systemd-run --user` unit, in front of a target. Each test's target is a
//! shell that tries the operations the view must allow or refuse and prints
//! one `name: result` line per operation; the test reads those lines.
//!
//! Run from `target/`, not from the AppArmor profile's path, so these tests
//! need a host that lets an unprivileged program create a user namespace.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const RESTRICT: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

fn sandbox() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tunel-sandbox"))
}

/// Fails at once, with the reason, on a host where an unprivileged program
/// cannot create a user namespace: every other failure here would be that.
fn require_userns() {
    if let Ok(v) = fs::read_to_string(RESTRICT) {
        assert_eq!(
            v.trim(),
            "0",
            "kernel.apparmor_restrict_unprivileged_userns is {}: these tests run tunel-sandbox from target/, \
             where no AppArmor profile grants it a user namespace, so they need \
             `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` on a development host",
            v.trim()
        );
    }
}

/// A scratch directory under the checkout's `tmp/`, never under `/tmp`: a
/// policy path under `/tmp` beside `private-tmp` is refused by design.
struct Fx {
    dir: tempfile::TempDir,
    name: String,
}

static SEQ: AtomicUsize = AtomicUsize::new(0);

impl Fx {
    fn new(label: &str) -> Fx {
        require_userns();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/tunel-sandbox-tests");
        fs::create_dir_all(&root).expect("create tmp/tunel-sandbox-tests");
        // Policy paths and WorkingDirectory= are refused with `..` in them.
        let root = root
            .canonicalize()
            .expect("canonical tmp/tunel-sandbox-tests");
        let dir = tempfile::Builder::new()
            .prefix(&format!("{label}-"))
            .tempdir_in(&root)
            .expect("tempdir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "tunel-sandbox-test-{label}-{}-{}-{nanos}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        );
        let fx = Fx { dir, name };
        fs::create_dir(fx.path("creds")).unwrap();
        fx
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn s(&self, rel: &str) -> String {
        self.path(rel).display().to_string()
    }

    /// The required lines, with this fixture's own credential tree, then `body`.
    fn policy(&self, body: &str) -> String {
        format!(
            "tunel-sandbox-policy 1\nready resident\ncredentials-hide {}\n{body}",
            self.s("creds")
        )
    }

    /// Runs `sh -c script sh args…` under the sandbox with `policy` as one
    /// `systemd-run --user --wait --pipe` unit. `--wait` returns when the unit
    /// has ended, with its exit status.
    fn run(&self, policy: &str, script: &str, args: &[String]) -> Run {
        let file = self.path("policy");
        fs::write(&file, policy).unwrap();
        let out = Command::new("systemd-run")
            .args(["--user", "--wait", "--pipe", "--collect", "--quiet"])
            .arg(format!("--unit={}", self.name))
            .arg(format!(
                "--property=WorkingDirectory={}",
                self.dir.path().display()
            ))
            .arg("--")
            .arg(sandbox())
            .arg("--policy")
            .arg(&file)
            .args(["--", "sh", "-c", script, "sh"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run systemd-run");
        Run {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The result the target printed for `name`.
    #[track_caller]
    fn get(&self, name: &str) -> &str {
        let prefix = format!("{name}: ");
        self.stdout
            .lines()
            .find_map(|l| l.strip_prefix(prefix.as_str()))
            .unwrap_or_else(|| panic!("no line for {name}; {self:#?}"))
    }

    #[track_caller]
    fn expect(&self, name: &str, want: &str) {
        let got = self.get(name);
        assert!(
            got.contains(want),
            "{name}: want {want:?}, got {got:?}; {self:#?}"
        );
    }

    #[track_caller]
    fn ran(&self) {
        assert_eq!(self.code, Some(0), "the target ran and exited 0; {self:#?}");
    }

    #[track_caller]
    fn refused(&self) {
        assert_eq!(self.code, Some(70), "refused with exit 70; {self:#?}");
        assert!(
            !self.stdout.contains("TARGET RAN"),
            "the target never ran; {self:#?}"
        );
    }
}

/// `try NAME CMD…` prints `NAME: ok` and the command's output, or
/// `NAME: <its error>`.
const TRY: &str = r#"try() { n=$1; shift; if out=$("$@" 2>&1); then echo "$n: ok $out"; else echo "$n: $out"; fi; }
echo "TARGET RAN"
"#;

fn script(body: &str) -> String {
    format!("{TRY}{body}")
}

const ROFS: &str = "Read-only file system";
const DENIED: &str = "Permission denied";

#[test]
fn interface_version_prints_one() {
    let out = Command::new(sandbox())
        .arg("--interface-version")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n");
}

#[test]
fn the_shared_helper_finds_this_binary() {
    assert_eq!(proto::testing::workspace_bin("tunel-sandbox"), sandbox());
}

#[test]
fn rw_is_writable_ro_is_read_only_and_a_nested_ro_holds() {
    let fx = Fx::new("rwro");
    fs::create_dir_all(fx.path("proj/pindir")).unwrap();
    fs::write(fx.path("proj/pinned"), "pinned").unwrap();
    fs::create_dir(fx.path("outside")).unwrap();
    fs::create_dir(fx.path("ro-alone")).unwrap();
    let policy = fx.policy(&format!(
        "rw {proj}\nro {proj}/pinned\nro {proj}/pindir\nro {ro}\nro-cgroup\n",
        proj = fx.s("proj"),
        ro = fx.s("ro-alone")
    ));
    let r = fx.run(
        &policy,
        &script(
            r#"try w-proj sh -c 'echo x > "$1/new"' sh "$1"
try w-pinned sh -c 'echo x > "$1/pinned"' sh "$1"
try r-pinned cat "$1/pinned"
try w-pindir touch "$1/pindir/x"
try w-outside touch "$2/x"
try w-ro-alone touch "$3/x"
try w-cgroup mkdir "/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/tunel-sandbox-test"
"#,
        ),
        &[fx.s("proj"), fx.s("outside"), fx.s("ro-alone")],
    );
    r.ran();
    r.expect("w-proj", "ok");
    r.expect("w-pinned", ROFS);
    r.expect("r-pinned", "ok pinned");
    r.expect("w-pindir", ROFS);
    r.expect("w-outside", ROFS);
    r.expect("w-ro-alone", ROFS);
    r.expect("w-cgroup", ROFS);
    assert_eq!(
        fs::read_to_string(fx.path("proj/new")).unwrap(),
        "x\n",
        "the write landed on the host"
    );
}

#[test]
fn a_hidden_path_is_unreachable() {
    let fx = Fx::new("hide");
    fs::create_dir(fx.path("secret-dir")).unwrap();
    fs::write(fx.path("secret-dir/f"), "secret").unwrap();
    fs::write(fx.path("secret-file"), "secret").unwrap();
    fs::write(fx.path("visible"), "visible").unwrap();
    let policy = fx.policy(&format!(
        "hide {}\nhide {}\n",
        fx.s("secret-dir"),
        fx.s("secret-file")
    ));
    let r = fx.run(
        &policy,
        &script(
            r#"try ls-dir ls "$1"
try r-in-dir cat "$1/f"
try r-file cat "$2"
try r-visible cat "$3"
"#,
        ),
        &[fx.s("secret-dir"), fx.s("secret-file"), fx.s("visible")],
    );
    r.ran();
    r.expect("ls-dir", DENIED);
    r.expect("r-in-dir", DENIED);
    r.expect("r-file", DENIED);
    r.expect("r-visible", "ok visible");
}

#[test]
fn private_tmp_whose_sources_live_under_a_hidden_path_works() {
    let fx = Fx::new("ptmp");
    for d in ["store/t", "store/v"] {
        fs::create_dir_all(fx.path(d)).unwrap();
        fs::set_permissions(fx.path(d), fs::Permissions::from_mode(0o1777)).unwrap();
    }
    let marker = format!("tunel-sandbox-ptmp-{}", fx.name);
    let policy = fx.policy(&format!(
        "hide {store}\nprivate-tmp {store}/t {store}/v\n",
        store = fx.s("store")
    ));
    let r = fx.run(
        &policy,
        &script(
            r#"try w-tmp sh -c 'echo in-tmp > "/tmp/$1"' sh "$1"
try w-var-tmp sh -c 'echo in-var-tmp > "/var/tmp/$1"' sh "$1"
try ls-store ls "$2"
try tmp-mode stat -c %a /tmp
"#,
        ),
        &[marker.clone(), fx.s("store")],
    );
    r.ran();
    r.expect("w-tmp", "ok");
    r.expect("w-var-tmp", "ok");
    r.expect("ls-store", DENIED);
    r.expect("tmp-mode", "ok 1777");
    assert_eq!(
        fs::read_to_string(fx.path("store/t").join(&marker)).unwrap(),
        "in-tmp\n"
    );
    assert_eq!(
        fs::read_to_string(fx.path("store/v").join(&marker)).unwrap(),
        "in-var-tmp\n"
    );
    assert!(
        !Path::new("/tmp").join(&marker).exists(),
        "nothing landed in the host's /tmp"
    );
}

#[test]
fn a_restriction_under_tmp_beside_private_tmp_is_refused() {
    let fx = Fx::new("tmpcover");
    for d in ["t", "v"] {
        fs::create_dir(fx.path(d)).unwrap();
        fs::set_permissions(fx.path(d), fs::Permissions::from_mode(0o1777)).unwrap();
    }
    let policy = fx.policy(&format!(
        "rw /tmp/{}\nprivate-tmp {} {}\n",
        fx.name,
        fx.s("t"),
        fx.s("v")
    ));
    let r = fx.run(&policy, &script(""), &[]);
    r.refused();
    assert!(r.stderr.contains("tunel-sandbox: policy "), "{r:#?}");
}

#[test]
fn the_target_reads_its_own_credential_by_path_and_nothing_else() {
    let fx = Fx::new("credown");
    for (unit, text) in [
        ("own.service", "my prompt"),
        ("other.service", "their prompt"),
    ] {
        fs::create_dir(fx.path(&format!("creds/{unit}"))).unwrap();
        fs::write(fx.path(&format!("creds/{unit}/prompt")), text).unwrap();
    }
    // The tree sits inside a writable path here, so the own directory's
    // read-only bind is the sandbox's doing and not the read-only pass's.
    let policy = fx.policy(&format!(
        "rw {}\ncredentials-own {}\n",
        fx.s("creds"),
        fx.s("creds/own.service")
    ));
    let r = fx.run(
        &policy,
        &script(
            r#"try r-own cat "$1/own.service/prompt"
try r-other cat "$1/other.service/prompt"
try ls-tree ls "$1"
try w-own touch "$1/own.service/x"
try w-tree mkdir "$1/new.service"
"#,
        ),
        &[fx.s("creds")],
    );
    r.ran();
    r.expect("r-own", "ok my prompt");
    r.expect("r-other", "No such file or directory");
    r.expect("ls-tree", DENIED);
    r.expect("w-own", ROFS);
    assert!(!r.get("w-tree").starts_with("ok"), "{r:#?}");
}

#[test]
fn the_credential_tree_alone_is_unreachable() {
    let fx = Fx::new("credhide");
    fs::create_dir(fx.path("creds/own.service")).unwrap();
    fs::write(fx.path("creds/own.service/prompt"), "my prompt").unwrap();
    fs::create_dir(fx.path("hidden-dir")).unwrap();
    let r = fx.run(
        &fx.policy(&format!("hide {}\n", fx.s("hidden-dir"))),
        &script(
            r#"try r-own cat "$1/own.service/prompt"
try ls-tree ls "$1"
try ino-tree stat -c %d:%i "$1"
try ino-hidden stat -c %d:%i "$2"
"#,
        ),
        &[fx.s("creds"), fx.s("hidden-dir")],
    );
    r.ran();
    r.expect("r-own", DENIED);
    r.expect("ls-tree", DENIED);
    assert_ne!(
        r.get("ino-tree"),
        r.get("ino-hidden"),
        "the cover is its own directory, not the shared hide inode; {r:#?}"
    );
}

#[test]
fn a_missing_mandatory_path_refuses_and_an_optional_one_is_skipped() {
    let fx = Fx::new("missing");
    let absent = fx.s("absent");
    let r = fx.run(&fx.policy(&format!("rw {absent}\n")), &script(""), &[]);
    r.refused();
    assert!(
        r.stderr
            .lines()
            .any(|l| l.starts_with(&format!("tunel-sandbox: binds {absent}: ENOENT"))),
        "one step line names the step, the path and the errno; {r:#?}"
    );

    let r = fx.run(
        &fx.policy(&format!("rw? {absent}\nhide? {absent}\nro? {absent}\n")),
        &script(""),
        &[],
    );
    r.ran();

    let r = fx.run(&fx.policy(&format!("hide {absent}\n")), &script(""), &[]);
    r.refused();
    assert!(
        r.stderr
            .contains(&format!("tunel-sandbox: hide {absent}: ENOENT")),
        "{r:#?}"
    );
}

#[test]
fn a_target_that_does_not_resolve_in_the_view_refuses() {
    let fx = Fx::new("resolve");
    fs::write(fx.path("prog"), "#!/bin/sh\necho TARGET RAN\n").unwrap();
    fs::set_permissions(fx.path("prog"), fs::Permissions::from_mode(0o755)).unwrap();
    // Hidden in the view, so it does not resolve there although it does on the host.
    let file = fx.path("policy");
    fs::write(&file, fx.policy(&format!("hide {}\n", fx.s("prog")))).unwrap();
    let out = Command::new("systemd-run")
        .args(["--user", "--wait", "--pipe", "--collect", "--quiet"])
        .arg(format!("--unit={}", fx.name))
        .arg("--")
        .arg(sandbox())
        .arg("--policy")
        .arg(&file)
        .arg("--")
        .arg(fx.path("prog"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let r = Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    r.refused();
    assert!(
        r.stderr
            .contains(&format!("tunel-sandbox: resolve {}: EACCES", fx.s("prog"))),
        "{r:#?}"
    );
}

/// Stops a unit left running by a test, whatever the test's outcome.
struct StopOnDrop(String);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", &self.0])
            .status();
    }
}

fn show_main_pid(unit: &str) -> String {
    let out = Command::new("systemctl")
        .args(["--user", "show", "--property=MainPID", "--value", unit])
        .output()
        .expect("systemctl --user show");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn the_resident_shape_forks_nothing_and_passes_the_notify_socket_on() {
    let fx = Fx::new("resident");
    let file = fx.path("policy");
    fs::write(&file, fx.policy("")).unwrap();
    // Type=notify as tunel-cp runs a resident. The target never sends
    // READY=1, so the start fails once it exits; what it printed first is
    // what is checked.
    let out = Command::new("systemd-run")
        .args(["--user", "--wait", "--pipe", "--collect", "--quiet", "--expand-environment=no"])
        .args(["--property=Type=notify", "--property=NotifyAccess=main"])
        .arg(format!("--unit={}", fx.name))
        .arg("--")
        .arg(sandbox())
        .arg("--policy")
        .arg(&file)
        .args([
            "--",
            "sh",
            "-c",
            r#"echo "self: $$"; echo "main: $(systemctl --user show --property=MainPID --value "$1")"; echo "notify: ${NOTIFY_SOCKET:-unset}"; echo "exe: $(readlink /proc/$$/exe)""#,
            "sh",
        ])
        .arg(format!("{}.service", fx.name))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let r = Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    let me = r.get("self").to_string();
    assert_eq!(
        r.get("main"),
        me,
        "the target is the unit's main process: no fork; {r:#?}"
    );
    assert!(
        r.get("notify").starts_with('/') || r.get("notify").starts_with('@'),
        "NOTIFY_SOCKET reached the target; {r:#?}"
    );
    assert!(
        !r.get("exe").contains("tunel-sandbox"),
        "the main process is the target's image; {r:#?}"
    );
}

#[test]
fn the_app_shape_is_acknowledged_only_after_the_target_runs() {
    let fx = Fx::new("app");
    let fifo = fx.path("hold");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    fs::write(fx.path("broken"), "#!/nonexistent/interpreter\n").unwrap();
    fs::set_permissions(fx.path("broken"), fs::Permissions::from_mode(0o755)).unwrap();
    let file = fx.path("policy");
    fs::write(&file, fx.policy("").replace("ready resident", "ready app")).unwrap();
    // Without --wait, systemd-run returns once the start job is done: for
    // Type=notify, when READY=1 arrives, or when the unit fails first.
    let start = |unit: &str, target: &[&Path]| {
        Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet"])
            .args(["--property=Type=notify", "--property=NotifyAccess=all"])
            .arg(format!("--unit={unit}"))
            .arg("--")
            .arg(sandbox())
            .arg("--policy")
            .arg(&file)
            .arg("--")
            .args(target)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let unit = format!("{}-ok", fx.name);
    let _stop = StopOnDrop(format!("{unit}.service"));
    // The target blocks opening the fifo until the unit is stopped.
    let read = format!("read x < '{}'", fifo.display());
    let out = start(&unit, &[Path::new("sh"), Path::new("-c"), Path::new(&read)]);
    assert!(
        out.status.success(),
        "a running target is acknowledged: {out:?}"
    );
    let pid = show_main_pid(&format!("{unit}.service"));
    // Its exe link is not readable from outside its user namespace; its
    // command line is, and is the sandbox's own until the execve.
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).expect("the main process exists");
    assert!(
        cmdline.starts_with(b"sh\0-c\0read x"),
        "MainPID {pid} is the target: {:?}",
        String::from_utf8_lossy(&cmdline)
    );

    let out = start(&format!("{}-broken", fx.name), &[&fx.path("broken")]);
    assert!(
        !out.status.success(),
        "a target whose execve fails is never acknowledged: {out:?}"
    );
}

/// A pin reached through a symlink is ordered by where it really is, so it
/// stays read-only inside the writable tree whatever the literal depths and
/// whatever order the lines come in; and at one path, `ro` wins over `rw`.
#[test]
fn a_pin_reached_through_a_symlink_holds_inside_a_writable_tree() {
    let fx = Fx::new("ropin");
    let proj = fx.path("a/b/c/proj");
    fs::create_dir_all(&proj).unwrap();
    for f in ["shallow", "equal", "same"] {
        fs::write(proj.join(f), "pinned").unwrap();
    }
    fs::create_dir_all(fx.path("p/q/r")).unwrap();
    // Shallower literal path than the writable tree.
    std::os::unix::fs::symlink(proj.join("shallow"), fx.path("link")).unwrap();
    // The same literal depth as the writable tree.
    std::os::unix::fs::symlink(proj.join("equal"), fx.path("p/q/r/link")).unwrap();
    let pins = format!(
        "ro {}\nro {}\nro {}/same\n",
        fx.s("link"),
        fx.s("p/q/r/link"),
        fx.s("a/b/c/proj")
    );
    let rw = format!(
        "rw {}\nrw {}/same\n",
        fx.s("a/b/c/proj"),
        fx.s("a/b/c/proj")
    );
    for (order, body) in [
        ("rw first", format!("{rw}{pins}")),
        ("pins first", format!("{pins}{rw}")),
    ] {
        let r = fx.run(
            &fx.policy(&body),
            &script(
                r#"for f in shallow equal same; do try "w-$f" sh -c 'echo overwritten > "$1"' sh "$1/$f"; done
try w-proj touch "$1/new"
"#,
            ),
            &[fx.s("a/b/c/proj")],
        );
        r.ran();
        for f in ["shallow", "equal", "same"] {
            r.expect(&format!("w-{f}"), ROFS);
            assert_eq!(
                fs::read_to_string(proj.join(f)).unwrap(),
                "pinned",
                "{order}: {f} unchanged on the host"
            );
        }
        r.expect("w-proj", "ok");
    }
}

#[test]
fn a_restriction_that_resolves_under_tmp_beside_private_tmp_is_refused() {
    let fx = Fx::new("tmplink");
    for d in ["t", "v"] {
        fs::create_dir(fx.path(d)).unwrap();
        fs::set_permissions(fx.path(d), fs::Permissions::from_mode(0o1777)).unwrap();
    }
    // The policy's own check reads the literal path, which is not under /tmp.
    std::os::unix::fs::symlink("/tmp", fx.path("tmplink")).unwrap();
    let policy = fx.policy(&format!(
        "rw {}\nprivate-tmp {} {}\n",
        fx.s("tmplink"),
        fx.s("t"),
        fx.s("v")
    ));
    let r = fx.run(&policy, &script(""), &[]);
    r.refused();
    assert!(
        r.stderr.contains(&format!(
            "tunel-sandbox: policy {}: EINVAL",
            fx.s("tmplink")
        )) && r.stderr.contains("private-tmp covers"),
        "{r:#?}"
    );
}

/// A private-tmp source is bound onto /tmp recursively and made writable
/// there, so a pin inside it would be copied writable. Reached through a
/// symlink, the policy's textual check cannot see it; the sandbox refuses.
#[test]
fn a_pin_inside_a_private_tmp_source_is_refused() {
    let fx = Fx::new("srcpin");
    for d in ["t", "v"] {
        fs::create_dir(fx.path(d)).unwrap();
        fs::set_permissions(fx.path(d), fs::Permissions::from_mode(0o1777)).unwrap();
    }
    fs::write(fx.path("t/pinned"), "pinned").unwrap();
    std::os::unix::fs::symlink(fx.path("t/pinned"), fx.path("pinlink")).unwrap();
    let policy = fx.policy(&format!(
        "ro {}\nprivate-tmp {} {}\n",
        fx.s("pinlink"),
        fx.s("t"),
        fx.s("v")
    ));
    let r = fx.run(
        &policy,
        &script("try w-pin sh -c 'echo overwritten > /tmp/pinned'\n"),
        &[],
    );
    r.refused();
    assert!(
        r.stderr.contains(&format!(
            "tunel-sandbox: policy {}: EINVAL",
            fx.s("pinlink")
        )) && r.stderr.contains("private-tmp source"),
        "{r:#?}"
    );
    assert_eq!(fs::read_to_string(fx.path("t/pinned")).unwrap(), "pinned");
}

/// The direct helper shares the test's mount namespace before unshare, so
/// these host-/tmp sources are the same paths on both sides of the boundary.
#[test]
fn host_tmp_sources_keep_their_marker_correspondence() {
    let fx = Fx::new("host-tmp");
    let host = tempfile::Builder::new()
        .prefix("tunel-sandbox-marker-")
        .tempdir_in("/tmp")
        .unwrap();
    let tmp = host.path().join("tmp");
    let var_tmp = host.path().join("var-tmp");
    fs::create_dir(&tmp).unwrap();
    fs::create_dir(&var_tmp).unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o1777)).unwrap();
    fs::set_permissions(&var_tmp, fs::Permissions::from_mode(0o1777)).unwrap();
    fs::write(tmp.join("before"), "host-tmp").unwrap();
    fs::write(var_tmp.join("before"), "host-var-tmp").unwrap();
    let policy = fx.policy(&format!(
        "private-tmp {} {}\nro-cgroup\n",
        tmp.display(),
        var_tmp.display()
    ));
    let file = fx.path("policy");
    fs::write(&file, policy).unwrap();
    let out = Command::new(sandbox()).arg("--policy").arg(file)
        .args(["--", "/bin/sh", "-c", "test \"$(cat /tmp/before)\" = host-tmp && test \"$(cat /var/tmp/before)\" = host-var-tmp && printf target-tmp > /tmp/after && printf target-var-tmp > /var/tmp/after"])
        .stdin(Stdio::null()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(tmp.join("after")).unwrap(), "target-tmp");
    assert_eq!(
        fs::read_to_string(var_tmp.join("after")).unwrap(),
        "target-var-tmp"
    );
}

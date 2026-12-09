//! Run the compiled helper over its real socket to check envelope parsing,
//! validation order, reply delivery and side effects that library tests cannot
//! exercise. Only `wg` is stubbed. The config, registry and socket use real files.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use proto::identity::Keys;

const PEER_A: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const PEER_B: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=";

fn helper_bin() -> PathBuf {
    // The integration binary is beside the crate binaries, possibly under `deps`.
    let mut p = std::env::current_exe().expect("test exe");
    p.pop();
    if p.ends_with("deps") {
        p.pop();
    }
    p.join("tunel-wg-helper")
}

/// The stub records `set` invocations so tests can check the privileged
/// commands issued. The `show` result is fixed independently of those calls.
fn write_wg_stub(dir: &Path, table: &str) -> PathBuf {
    let stub = dir.join("wg-stub.sh");
    let calls = dir.join("wg-calls.txt");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = show ]; then\n\
             printf '%s'\n\
             exit 0\n\
             fi\n\
             echo \"$@\" >> {calls}\n\
             exit 0\n",
            calls = calls.display(),
        )
        .replace("'%s'", &format!("'{table}'")),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&stub, perms).unwrap();
    stub
}

fn wg_calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("wg-calls.txt")).unwrap_or_default()
}

fn conf_text() -> String {
    format!(
        "[Interface]\nAddress = 10.7.0.1/24\nPrivateKey = SERVER\nListenPort = 51820\n\n\
         # phone-a\n[Peer]\nPublicKey = {PEER_A}\nAllowedIPs = 10.7.0.2/32\n\n\
         # phone-b enrolled 9999999999999\n[Peer]\nPublicKey = {PEER_B}\nAllowedIPs = 10.7.0.3/32\n"
    )
}

struct Stack {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    socket: PathBuf,
    conf: PathBuf,
    child: Child,
    keys: Keys,
    device_id: String,
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn boot(table: &str) -> Stack {
    boot_in(tempfile::tempdir().unwrap(), table)
}

fn boot_in(tmp: tempfile::TempDir, table: &str) -> Stack {
    let dir = tmp.path().to_path_buf();
    let keys = Keys::generate();
    let device_id = "dev-1".to_string();

    let registry = dir.join("registry.json");
    std::fs::write(
        &registry,
        serde_json::json!({
            "devices": {
                &device_id: {
                    "device_id": &device_id,
                    "name": "a phone",
                    "sign_pub": hex::encode(keys.sign.verifying_key().as_bytes()),
                },
                "dev-2": { "device_id": "dev-2", "name": "another", "sign_pub": "00".repeat(32) }
            }
        })
        .to_string(),
    )
    .unwrap();

    let conf = dir.join("wg0.conf");
    std::fs::write(&conf, conf_text()).unwrap();

    let config = dir.join("tunneld.toml");
    std::fs::write(
        &config,
        format!(
            "registry_path = \"{}\"\nsubnet_base = \"10.7.0\"\n",
            registry.display()
        ),
    )
    .unwrap();

    let stub = write_wg_stub(&dir, table);
    let socket = dir.join("h.sock");
    let mut child = Command::new(helper_bin())
        .arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(&config)
        .arg("--conf")
        .arg(&conf)
        .arg("--wg-command")
        .arg(&stub)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the helper");

    // Wait for the listening log, not the socket path. The path exists after
    // `bind()` but before `listen()`, so checking existence allowed refused
    // connections under load. The log follows `bind_socket` returning.
    // Keep draining stdout for the helper's lifetime so a full pipe cannot block
    // it, and forward lines to the test output for diagnosis.
    let (listening_tx, listening) = std::sync::mpsc::channel::<()>();
    let stdout = child.stdout.take().expect("the helper's stdout");
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            eprintln!("helper: {line}");
            if line.contains("wg helper listening") {
                let _ = listening_tx.send(());
            }
        }
    });

    // Construct the guard before waiting so a readiness panic kills the helper
    // through `Drop` rather than leaving it running.
    let mut stack = Stack {
        _dir: tmp,
        dir,
        socket,
        conf,
        child,
        keys,
        device_id,
    };
    proto::testing::wait_past(
        proto::testing::PROCESS_START,
        "the helper to say it is listening",
        || {
            if let Some(status) = stack.child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!("the helper exited first: {status}"));
            }
            Ok(listening.try_recv().ok())
        },
    );
    stack
}

impl Stack {
    /// Sign the payload as the phone does before the tunnel daemon forwards it.
    fn request(&self, ip: &str, last_seen_at: u64) -> serde_json::Value {
        let payload = serde_json::json!({
            "action": "revoke_device",
            "device_id": &self.device_id,
            "nonce": "n1",
        });
        let body = proto::identity::signed_body(&self.keys, &payload);
        serde_json::json!({
            "action": "revoke_device",
            "device_id": &self.device_id,
            "ip": ip,
            "last_seen_at": last_seen_at,
            "payload": body["payload"],
            "sig": body["sig"],
            "sign_pub": hex::encode(self.keys.sign.verifying_key().as_bytes()),
        })
    }

    fn ask(&self, req: &serde_json::Value) -> serde_json::Value {
        let stream = UnixStream::connect(&self.socket).expect("connect");
        let mut w = stream.try_clone().unwrap();
        writeln!(w, "{req}").unwrap();
        w.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("a JSON reply")
    }

    fn ask_raw(&self, text: &str) -> serde_json::Value {
        let stream = UnixStream::connect(&self.socket).expect("connect");
        let mut w = stream.try_clone().unwrap();
        writeln!(w, "{text}").unwrap();
        w.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("a JSON reply")
    }
}

/// Check both removal effects: deleting only the config block leaves traffic
/// flowing until restart, while removing only the live peer restores it on
/// the next `wg-quick up`.
#[test]
fn a_verified_request_removes_the_peer_from_the_interface_and_the_file() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["ok"], serde_json::json!(true), "reply was {reply}");
    assert_eq!(reply["peer_pub"], serde_json::json!(PEER_A));

    let calls = wg_calls(&s.dir);
    assert!(
        calls.contains(&format!("set wg0 peer {PEER_A} remove")),
        "root was not asked to remove the peer; it ran: {calls:?}"
    );
    assert_eq!(calls.lines().count(), 1, "exactly one wg call: {calls:?}");

    let after = std::fs::read_to_string(&s.conf).unwrap();
    assert!(!after.contains(PEER_A), "A survived in the file: {after}");
    assert!(!after.contains("# phone-a"), "A's comment was orphaned");
    assert!(after.contains(PEER_B), "B was removed too: {after}");
    assert!(after.contains("ListenPort = 51820"));
}

/// Verification after removal would disconnect the peer before refusing.
#[test]
fn a_forged_signature_is_refused_before_anything_runs() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    let stranger = Keys::generate();
    let body = proto::identity::signed_body(
        &stranger,
        &serde_json::json!({"action": "revoke_device", "device_id": &s.device_id, "nonce": "n1"}),
    );
    req["sig"] = body["sig"].clone();
    req["payload"] = body["payload"].clone();
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("bad-signature"));
    assert_eq!(
        wg_calls(&s.dir),
        "",
        "root ran something for a forged request"
    );
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// The signed target must match the envelope target. Enrolment of the signing
/// device does not permit changing the target after signing.
#[test]
fn one_devices_signature_cannot_revoke_another() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    req["device_id"] = serde_json::json!("dev-2");
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("not-this-device"));
    assert_eq!(wg_calls(&s.dir), "");
}

#[test]
fn a_payload_signed_for_another_action_is_refused() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    let body = proto::identity::signed_body(
        &s.keys,
        &serde_json::json!({"action": "stop", "device_id": &s.device_id, "nonce": "n1"}),
    );
    req["payload"] = body["payload"].clone();
    req["sig"] = body["sig"].clone();
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("not-this-device"));
    assert_eq!(wg_calls(&s.dir), "");
}

#[test]
fn an_address_no_peer_holds_is_unknown() {
    let s = boot(&format!("{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("unknown-address"));
    assert_eq!(wg_calls(&s.dir), "");
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// Protect the address the operator uses to reach the machine. Refuse it
/// before querying the interface.
#[test]
fn the_servers_own_address_is_never_removable() {
    let s = boot(&format!("SERVERKEY=\t10.7.0.1/32\n{PEER_A}\t10.7.0.2/32\n"));
    let reply = s.ask(&s.request("10.7.0.1", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("server-address"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// A newer peer enrolment indicates address reuse by another device.
/// The `PEER_B` block is dated far in the future relative to `last_seen_at`.
#[test]
fn a_peer_enrolled_after_the_record_is_refused() {
    let s = boot(&format!("{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.3", 1_000));
    assert_eq!(
        reply["reason"],
        serde_json::json!("peer-enrolled-after-record")
    );
    assert_eq!(wg_calls(&s.dir), "");
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_B));
}

/// The test checks that the helper allows removal when the record is newer than
/// enrolment, so the address-reuse test cannot pass against a helper that
/// refuses all removals.
#[test]
fn the_same_peer_comes_out_for_a_record_newer_than_its_enrolment() {
    let s = boot(&format!("{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.3", 99_999_999_999_999));
    assert_eq!(reply["ok"], serde_json::json!(true), "reply was {reply}");
    assert!(!std::fs::read_to_string(&s.conf).unwrap().contains(PEER_B));
}

/// The helper keeps the config block when live removal fails. Otherwise the
/// config would report removal while the peer still carried traffic.
#[test]
fn a_failing_wg_leaves_the_config_untouched() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    std::fs::write(
        s.dir.join("wg-stub.sh"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = show ]; then printf '{PEER_A}\\t10.7.0.2/32\\n'; exit 0; fi\nexit 3\n"
        ),
    )
    .unwrap();
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("wg-failed"));
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

#[test]
fn an_unreadable_config_is_conf_failed() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    std::fs::remove_file(&s.conf).unwrap();
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("conf-failed"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// Malformed input must not expose parser diagnostics to an unauthenticated
/// sender.
#[test]
fn an_unparseable_request_is_refused_without_explanation() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let reply = s.ask_raw("{not json");
    assert_eq!(reply["reason"], serde_json::json!("bad-signature"));
    assert_eq!(reply.as_object().unwrap().len(), 2, "reply was {reply}");
    assert_eq!(wg_calls(&s.dir), "");
}

/// Assert the full mode: checking only group bits would also accept 0666,
/// which allows every account on the machine to connect.
#[test]
fn the_socket_is_group_only() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&s.socket).unwrap().permissions(),
    ) & 0o777;
    assert_eq!(mode, 0o660, "socket mode was {mode:o}");
}

/// Unlike the forged-signature case, the payload, signature and envelope key
/// agree. Only a registry lookup can show the signing key is unenrolled.
/// Mutation: verify against `req.sign_pub` instead of the registry. Every other
/// test in this file still passed. This test failed.
#[test]
fn a_self_consistent_request_from_an_unenrolled_key_is_refused() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let stranger = Keys::generate();
    let payload = serde_json::json!({
        "action": "revoke_device",
        "device_id": &s.device_id,
        "nonce": "n1",
    });
    let body = proto::identity::signed_body(&stranger, &payload);
    let req = serde_json::json!({
        "action": "revoke_device",
        "device_id": &s.device_id,
        "ip": "10.7.0.2",
        "last_seen_at": 1_000,
        "payload": body["payload"],
        "sig": body["sig"],
        "sign_pub": hex::encode(stranger.sign.verifying_key().as_bytes()),
    });
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("not-this-device"));
    assert_eq!(wg_calls(&s.dir), "", "root ran something for a stranger");
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// The operator normally revokes another device from their phone. Requiring
/// the requester's key to identify the target would refuse that operation
/// while the self-revocation tests still passed.
#[test]
fn an_enrolled_device_may_revoke_a_different_enrolled_device() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let payload = serde_json::json!({
        "action": "revoke_device",
        "device_id": "dev-2",
        "nonce": "n1",
    });
    let body = proto::identity::signed_body(&s.keys, &payload);
    let req = serde_json::json!({
        "action": "revoke_device",
        "device_id": "dev-2",
        "ip": "10.7.0.2",
        "last_seen_at": 1_000,
        "payload": body["payload"],
        "sig": body["sig"],
        "sign_pub": hex::encode(s.keys.sign.verifying_key().as_bytes()),
    });
    let reply = s.ask(&req);
    assert_eq!(reply["ok"], serde_json::json!(true), "reply was {reply}");
    assert!(!std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// The tunnel daemon assembles the envelope, while the phone signs the
/// payload. Rewriting the envelope must not retarget the signed removal.
/// Mutation: remove the signed `device_id` comparison. This test and
/// `one_devices_signature_cannot_revoke_another` fail because both send an
/// envelope target that differs from the signed target.
#[test]
fn the_envelope_cannot_retarget_a_signed_approval() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let body = proto::identity::signed_body(
        &s.keys,
        &serde_json::json!({"action": "revoke_device", "device_id": "dev-2", "nonce": "n1"}),
    );
    let req = serde_json::json!({
        "action": "revoke_device",
        "device_id": "dev-9-somebody-else",
        "ip": "10.7.0.2",
        "last_seen_at": 1_000,
        "payload": body["payload"],
        "sig": body["sig"],
        "sign_pub": hex::encode(s.keys.sign.verifying_key().as_bytes()),
    });
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("not-this-device"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// A real install failed with only `Permission denied (os error 13)`, omitting
/// the syscall and path needed to diagnose directory permissions. Its bounding
/// set included `CAP_DAC_READ_SEARCH`, which grants traverse but not write.
/// Reproduce the permission failure with mode bits because this test has no
/// capabilities to drop. Both failures must name the syscall and socket path.
///
/// Skip under root: `CAP_DAC_OVERRIDE` permits binding in a 0500 directory,
/// after which the helper would remain in its accept loop.
///
/// Mutation: remove the bind's `.with_context`. Every other test in this file
/// still passed. This test failed on both diagnostic assertions.
#[test]
fn a_bind_that_cannot_happen_names_the_syscall_and_the_path() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root is not refused by a mode, only by a bounding set");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();

    // Supply both required keys so startup reaches the bind being tested.
    let registry = dir.join("registry.json");
    std::fs::write(&registry, r#"{"devices":{}}"#).unwrap();
    let config = dir.join("tunneld.toml");
    std::fs::write(
        &config,
        format!(
            "registry_path = \"{}\"\nsubnet_base = \"10.7.0\"\n",
            registry.display()
        ),
    )
    .unwrap();

    // Mode 0500 permits `path.exists()` but prevents socket creation. This
    // reproduces the directory-write failure of a 0710 production state directory
    // that root neither owns nor shares a group with.
    let closed = dir.join("closed");
    std::fs::create_dir(&closed).unwrap();
    let mut perms = std::fs::metadata(&closed).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o500);
    std::fs::set_permissions(&closed, perms).unwrap();
    let socket = closed.join("h.sock");

    let mut child = Command::new(helper_bin())
        .arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(&config)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the helper");

    // Bound the wait because a helper that unexpectedly binds will accept
    // connections indefinitely instead of exiting.
    let status = proto::testing::try_wait_past(
        proto::testing::PROCESS_START,
        "the helper to exit after failing to bind",
        || child.try_wait().map_err(|e| e.to_string()),
    );
    let status = status.unwrap_or_else(|failure| {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{failure}: it bound a socket in a directory it cannot write");
    });
    assert!(!status.success(), "the helper exited {status}");

    let mut said = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut said).unwrap();
    assert!(
        said.contains("bind"),
        "the error does not name the syscall: {said}"
    );
    assert!(
        said.contains(socket.to_str().unwrap()),
        "the error does not name the socket path: {said}"
    );
}

/// Without the shared config lock, removal could read before an `add-device`
/// append and replace the file without the new peer. That peer would keep its
/// live tunnel until `wg-quick up`, then unexpectedly lose it.
#[test]
fn a_removal_waits_for_the_wg_conf_lock() {
    // Use tmpfs to test lock ordering independently of disk fsync latency.
    // The locked replacement fsyncs the file and directory, measured taking up
    // to 2.4s on disk under concurrent test writes, exceeding the answer wait.
    // This test checks ordering, not durability.
    let s = boot_in(tmpfs_tempdir(), &format!("{PEER_A}\t10.7.0.2/32\n"));
    let held = tunel_wg_helper::wg_lock::try_hold(&s.conf).expect("the lock is free");
    let lock = tunel_wg_helper::wg_lock::lock_path(&s.conf);
    let helper_pid = s.child.id();

    let (tx, rx) = std::sync::mpsc::channel();
    let request = s.request("10.7.0.2", 1_000);
    let socket = s.socket.clone();
    std::thread::spawn(move || {
        let stream = UnixStream::connect(&socket).expect("connect");
        let mut w = stream.try_clone().unwrap();
        writeln!(w, "{request}").unwrap();
        w.flush().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let _ = tx.send(line);
    });

    // A `->` entry for the helper in `/proc/locks` proves it reached `flock`,
    // rather than merely delaying its reply. Skipping the lock produces a reply
    // and fails this wait immediately.
    proto::testing::wait("the helper to block on the wg0.conf lock", || {
        if let Ok(line) = rx.try_recv() {
            return Err(format!(
                "the helper answered while the lock was held: {line}"
            ));
        }
        Ok(blocked_on(&lock, helper_pid)?.then_some(()))
    });
    assert!(
        rx.try_recv().is_err(),
        "the helper answered while the lock was held"
    );
    assert!(
        std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A),
        "the file was rewritten under someone else's lock"
    );

    drop(held);
    let line = proto::testing::wait("the helper's answer once the lock is free", || {
        match rx.try_recv() {
            Ok(line) => Ok(Some(line)),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    });
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], serde_json::json!(true), "reply was {reply}");
    assert!(!std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// A resident mounts the runtime directory read-only. Check the socket path
/// length because the helper binds within the temporary directory.
fn tmpfs_tempdir() -> tempfile::TempDir {
    let candidates = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/dev/shm")]);
    let mut refused = Vec::new();
    let tmp = candidates
        .into_iter()
        .find_map(|base| match tempfile::tempdir_in(&base) {
            Ok(tmp) => Some(tmp),
            Err(e) => {
                refused.push(format!("{}: {e}", base.display()));
                None
            }
        })
        .unwrap_or_else(|| panic!("no writable tmpfs directory: {}", refused.join("; ")));
    // The `sun_path` field holds 108 bytes including the terminating NUL.
    let socket = tmp.path().join("h.sock");
    assert!(
        socket.as_os_str().len() < 108,
        "the socket path {} is too long to bind",
        socket.display()
    );
    tmp
}

/// Recognize the blocked-waiter format in `/proc/locks`:
/// `N: -> FLOCK ADVISORY WRITE <pid> <maj>:<min>:<inode> <start> <end>`.
fn blocked_on(path: &Path, pid: u32) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let ino = std::fs::metadata(path)
        .map_err(|e| format!("stat {}: {e}", path.display()))?
        .ino()
        .to_string();
    let pid = pid.to_string();
    let locks =
        std::fs::read_to_string("/proc/locks").map_err(|e| format!("read /proc/locks: {e}"))?;
    Ok(locks.lines().any(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        f.get(1) == Some(&"->")
            && f.get(5) == Some(&pid.as_str())
            && f.get(6).and_then(|dev_ino| dev_ino.rsplit(':').next()) == Some(ino.as_str())
    }))
}

/// The identity point (`01` followed by 31 zero bytes) is a small-order key.
/// Non-strict verification accepts [`FORGED_SIG`] from it over any message,
/// with no secret.
const WEAK_KEY_HEX: &str = "0100000000000000000000000000000000000000000000000000000000000000";

/// `01` followed by 63 zero bytes: the identity point as `R` and a zero
/// scalar, the same constant the updater's weak-key test uses.
fn forged_sig_b64() -> String {
    use base64::Engine as _;
    let mut sig = [0u8; 64];
    sig[0] = 0x01;
    base64::engine::general_purpose::STANDARD.encode(sig)
}

impl Stack {
    /// Enrol `sign_pub` as another device in the registry the helper reads on
    /// every request, keeping the devices `boot_in` wrote.
    fn enrol(&self, device_id: &str, sign_pub: &str) {
        let path = self.dir.join("registry.json");
        let mut registry: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        registry["devices"][device_id] = serde_json::json!({
            "device_id": device_id,
            "name": "a weak key",
            "sign_pub": sign_pub,
        });
        std::fs::write(&path, registry.to_string()).unwrap();
    }
}

/// The weak key is enrolled and the payload is a well-formed revoke for the
/// envelope's own target, so every check except the signature would pass and
/// only strict verification decides.
/// Observed mutation: replacing `verify_strict` with
/// `ed25519_dalek::Verifier::verify` in `check_signature` answered `ok: true`
/// and removed the peer. Every other test in this file still passed. This
/// test failed.
#[test]
fn a_weak_key_signature_is_refused() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    s.enrol("dev-weak", WEAK_KEY_HEX);
    let payload = serde_json::json!({
        "action": "revoke_device",
        "device_id": "dev-weak",
        "nonce": "n1",
    })
    .to_string();
    let req = serde_json::json!({
        "action": "revoke_device",
        "device_id": "dev-weak",
        "ip": "10.7.0.2",
        "last_seen_at": 1_000,
        "payload": payload,
        "sig": forged_sig_b64(),
        "sign_pub": WEAK_KEY_HEX,
    });
    let reply = s.ask(&req);
    assert_eq!(
        reply["reason"],
        serde_json::json!("bad-signature"),
        "reply was {reply}"
    );
    assert_eq!(wg_calls(&s.dir), "", "root ran something for a weak key");
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// Encoding faults are `bad-signature` at the helper, as every signature
/// fault is; only the updater separates `BadEncoding`. The enrolled key and
/// the payload are genuine, so only the `sig` field decides.
/// Observed mutation: answering `not-this-device` from the base64 decode's
/// error arm in `check_signature` failed this test alone.
#[test]
fn a_sig_that_is_not_valid_base64_is_bad_signature() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    req["sig"] = serde_json::json!("not valid base64 at all !!");
    let reply = s.ask(&req);
    assert_eq!(
        reply["reason"],
        serde_json::json!("bad-signature"),
        "reply was {reply}"
    );
    assert_eq!(wg_calls(&s.dir), "");
}

/// Observed mutation: answering `not-this-device` from the 64-byte length
/// conversion's error arm in `check_signature` failed this test alone.
#[test]
fn a_sig_of_the_wrong_decoded_length_is_bad_signature() {
    use base64::Engine as _;
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    req["sig"] = serde_json::json!(base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3]));
    let reply = s.ask(&req);
    assert_eq!(
        reply["reason"],
        serde_json::json!("bad-signature"),
        "reply was {reply}"
    );
    assert_eq!(wg_calls(&s.dir), "");
}

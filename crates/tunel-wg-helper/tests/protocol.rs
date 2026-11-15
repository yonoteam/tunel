//! The helper answered over its real socket, by its real binary.
//!
//! Every test here runs the compiled `tunel-wg-helper`, not a function call
//! into its library: what is being checked is that a request arriving on a
//! socket produces the right answer and the right side effects, and half of
//! the ways this can be wrong (a mis-parsed envelope, a check skipped in the
//! wiring, a reply that never gets written) are invisible to a unit test.
//!
//! `wg` is a stub script the test writes. That is the only seam — the config,
//! the registry and the socket are all real files handled by the real code.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use proto::identity::Keys;

const PEER_A: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const PEER_B: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=";

fn helper_bin() -> PathBuf {
    // The same convention the other integration suites use: the test binary
    // lives beside the crate's own binaries.
    let mut p = std::env::current_exe().expect("test exe");
    p.pop();
    if p.ends_with("deps") {
        p.pop();
    }
    p.join("tunel-wg-helper")
}

/// A stub `wg`. Prints a fixed `allowed-ips` table for `show`, and appends
/// every `set` invocation to a file so a test can assert what root was asked
/// to run.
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

/// Boots the real helper against temporary everything.
fn boot(table: &str) -> Stack {
    boot_in(tempfile::tempdir().unwrap(), table)
}

/// `boot`, with every file the helper touches in `tmp`.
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

    // Readiness is the helper's own word that it listens, not the socket
    // file. `UnixListener::bind` is `bind()` then `listen()`, and the path
    // exists from `bind()`: a connect in between is refused, which is what a
    // wait on `socket.exists()` let through under load. The helper logs
    // `wg helper listening` (to stdout) only after `bind_socket` returns.
    // The thread keeps draining the pipe for the helper's whole life, so a
    // full pipe can never block it, and passes every line on to the test's
    // own output.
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

    // Built before the wait so a helper that never binds is killed by `Drop`
    // when the wait panics, rather than outliving the test.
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
    /// A well-formed request, signed the way the control plane signs one.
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

/// The whole happy path: the peer leaves the interface *and* the file, and
/// the answer names the key that went.
///
/// Both halves are asserted because either alone is a way to be wrong that
/// looks like success — a peer removed from the file but not the interface
/// keeps carrying traffic until the next reboot, and one removed from the
/// interface but not the file comes back on the next `wg-quick up`.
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

/// A signature by the wrong key is refused, and **nothing runs**.
///
/// The second half is the one that matters. A helper that checked the
/// signature after shelling out would already have removed a peer by the time
/// it decided the request was forged.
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

/// A device may only revoke itself: a signature by A over "revoke A" put in
/// an envelope naming B is refused.
#[test]
fn one_devices_signature_cannot_revoke_another() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mut req = s.request("10.7.0.2", 1_000);
    req["device_id"] = serde_json::json!("dev-2");
    let reply = s.ask(&req);
    assert_eq!(reply["reason"], serde_json::json!("not-this-device"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// A key that verifies but signs a payload for a different action is refused.
/// A signature is authority to do one thing, not authority in general.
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

/// An address the live interface does not hold is `unknown-address`, and
/// nothing is touched.
#[test]
fn an_address_no_peer_holds_is_unknown() {
    let s = boot(&format!("{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("unknown-address"));
    assert_eq!(wg_calls(&s.dir), "");
    assert!(std::fs::read_to_string(&s.conf).unwrap().contains(PEER_A));
}

/// The server's own tunnel address is refused, and refused *before* the
/// interface is even consulted. It is the route the operator reaches the
/// machine on.
#[test]
fn the_servers_own_address_is_never_removable() {
    let s = boot(&format!("SERVERKEY=\t10.7.0.1/32\n{PEER_A}\t10.7.0.2/32\n"));
    let reply = s.ask(&s.request("10.7.0.1", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("server-address"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// A peer enrolled *after* the record was last used belongs to a different
/// device: the address was freed and reissued. Refused.
///
/// `PEER_B`'s block in `conf_text` is dated far in the future, so a request
/// carrying an ordinary `last_seen_at` cannot be about it.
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

/// The same peer, asked for by a record last seen *after* it was enrolled, is
/// removed. Without this the test above would pass against a helper that
/// refused everything.
#[test]
fn the_same_peer_comes_out_for_a_record_newer_than_its_enrolment() {
    let s = boot(&format!("{PEER_B}\t10.7.0.3/32\n"));
    let reply = s.ask(&s.request("10.7.0.3", 99_999_999_999_999));
    assert_eq!(reply["ok"], serde_json::json!(true), "reply was {reply}");
    assert!(!std::fs::read_to_string(&s.conf).unwrap().contains(PEER_B));
}

/// A failing `wg set` is reported, and the config is left alone — the file
/// must never say a peer is gone while the interface still carries it.
#[test]
fn a_failing_wg_leaves_the_config_untouched() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    // Rewrite the stub so `set` fails.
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

/// An unreadable config is `conf-failed`, and again nothing has run.
#[test]
fn an_unreadable_config_is_conf_failed() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    std::fs::remove_file(&s.conf).unwrap();
    let reply = s.ask(&s.request("10.7.0.2", 1_000));
    assert_eq!(reply["reason"], serde_json::json!("conf-failed"));
    assert_eq!(wg_calls(&s.dir), "");
}

/// Garbage gets one word back and no narration. The sender is not the
/// operator, and a parser that explains its own failures to an
/// unauthenticated caller is a probe.
#[test]
fn an_unparseable_request_is_refused_without_explanation() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let reply = s.ask_raw("{not json");
    assert_eq!(reply["reason"], serde_json::json!("bad-signature"));
    assert_eq!(reply.as_object().unwrap().len(), 2, "reply was {reply}");
    assert_eq!(wg_calls(&s.dir), "");
}

/// The socket lands 0660, exactly.
///
/// `mode & 0o060 != 0` would pass for 0666, which is every account on the
/// machine. The whole mode is asserted.
#[test]
fn the_socket_is_group_only() {
    let s = boot(&format!("{PEER_A}\t10.7.0.2/32\n"));
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&s.socket).unwrap().permissions(),
    ) & 0o777;
    assert_eq!(mode, 0o660, "socket mode was {mode:o}");
}

/// A stranger's request, self-consistent in every respect, is refused.
///
/// This is the attack the registry lookup exists for, and it is *not* the
/// forged-signature test above: there the signature was by one key while the
/// envelope named another, so it failed arithmetic. Here the signature, the
/// payload and the `sign_pub` all agree with each other perfectly. The only
/// thing wrong with the request is that the key signing it belongs to no
/// enrolled device — which nothing in the request itself can reveal, and only
/// this helper's own copy of the registry can settle.
///
/// Mutation: verify against `req.sign_pub` instead of the registry. Every
/// other test in this file still passes; this one fails.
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

/// One enrolled device revoking **another** is the whole point of the
/// feature, and it must work.
///
/// The operator taps a row on their phone to remove a device that is not the
/// phone in their hand. So the key signing the request belongs to the
/// *requester*, and the device named in it is the *target*, and the two are
/// different by construction. A helper that required them to be the same
/// would refuse every real revoke while passing every other test here.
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

/// The target named in the envelope must be the target that was signed.
///
/// The envelope is assembled by the control plane; the payload is what the
/// operator's phone put its key to. A signed approval to remove one device
/// must not be usable to remove a different one by rewriting the envelope
/// around it.
///
/// Mutation: drop the `device_id` comparison inside the signed payload. Every
/// other test still passes; this one fails.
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

/// A bind that cannot happen names the syscall and the path it failed on.
///
/// This is the failure the helper's first real install produced, and the whole
/// of what reached the journal was `Error: Permission denied (os error 13)` --
/// no syscall, no path, and therefore nothing pointing at the mode of the
/// directory the socket goes in, which was the answer. The cause there was a
/// capability (`CAP_DAC_READ_SEARCH` grants traverse, never write); the cause
/// reproduced here is the ordinary permission bits, because a test cannot drop
/// a capability it was never given. What is being asserted is the same thing
/// either way: the message the operator reads when the bind is refused.
///
/// Skipped as root, which is the reverse of the usual reason: `CAP_DAC_OVERRIDE`
/// comes free with uid 0, so a 0500 directory does not refuse root and the
/// helper would bind happily and then sit in its accept loop for ever.
///
/// Mutation: drop the `.with_context` from the bind's `?`. Every other test in
/// this file still passes; this one fails on both assertions.
#[test]
fn a_bind_that_cannot_happen_names_the_syscall_and_the_path() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root is not refused by a mode, only by a bounding set");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();

    // Enough config for the helper to reach `bind_socket` at all: it reads
    // both keys, and refuses to start without them, before it binds anything.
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

    // r-x------: readable and traversable, so `path.exists()` answers and the
    // helper gets as far as the bind, and not writable, so the bind is the
    // step that fails. The same shape as the real /etc/tunel/state, where the
    // directory is 0710 and root is neither its owner nor in its group.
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

    // A helper that *did* bind would never exit, so the wait is bounded and
    // running out of it is the failure it looks like rather than a hung suite.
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

/// The helper's rewrite of `wg0.conf` waits for the lock every writer of that
/// file takes. Without it, a removal racing a `tunneld add-device` reads the
/// file before the new block is appended and writes it back without it, and
/// the new device's peer is gone from the file while its tunnel still works,
/// until the next `wg-quick up` silently drops it.
#[test]
fn a_removal_waits_for_the_wg_conf_lock() {
    // On tmpfs, because the section under the lock ends in two fsyncs (the
    // rewritten file and its directory), and on a disk-backed temp directory
    // those were measured taking up to 2.4s while other tests were writing
    // heavily — longer than the wait for the answer below. This test is about
    // the order of lock and rewrite, not about durability, which tmpfs makes
    // free.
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

    // The kernel lists a process blocked in `flock` as a `->` entry on the
    // lock file's inode. Seeing the helper there is what proves it reached the
    // lock rather than merely not having answered yet; a helper that skips the
    // lock never appears and answers instead, which fails this wait at once.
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

/// A temporary directory on tmpfs: the session's runtime directory, or
/// `/dev/shm` where that is absent or cannot be written (inside a resident it
/// is mounted read-only). Checked against the socket path limit, since the
/// helper's socket is bound inside it.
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
    // `sun_path` holds 108 bytes including the terminating NUL.
    let socket = tmp.path().join("h.sock");
    assert!(
        socket.as_os_str().len() < 108,
        "the socket path {} is too long to bind",
        socket.display()
    );
    tmp
}

/// Whether `/proc/locks` shows `pid` blocked waiting for a lock on `path`'s
/// inode. A blocked waiter is listed as `N: -> FLOCK ADVISORY WRITE <pid>
/// <maj>:<min>:<inode> <start> <end>`.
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

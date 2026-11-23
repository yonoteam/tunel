//! `tunneld add-device` against real files: the real `DeskHost`, the real
//! binary and the real Ctrl-C, with `wg` and `tunel-updated` as stub scripts
//! and the daemon's `admin.sock` answered by the test. Nothing here runs the
//! real `wg` or touches `/etc`.

#[path = "common/install.rs"]
mod installer_fixture;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tunneld::add_device::{DeskHost, Host};

fn render_config(dir: &Path) {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let status = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("PREFIX", dir)
        .env("SHARE_DIR", dir.join("share"))
        .env("UPDATER_STORE", dir.join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", installer_fixture::binaries())
        .env("SKIP_PWA_BUILD", "1")
        .stdout(Stdio::null())
        .status()
        .expect("run install.sh");
    assert!(status.success());
}

fn executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

/// A stub `wg`. `set` is recorded and succeeds; `show … latest-handshakes`
/// reports a handshake for every peer in the config when `handshakes` is
/// true, and none otherwise.
fn wg_stub(dir: &Path, conf: &Path, handshakes: bool) -> PathBuf {
    let stub = dir.join("wg-stub.sh");
    let show = if handshakes {
        // Shell builtins only: the binary runs with a `PATH` holding nothing,
        // so that no real `wg` could ever be found by accident.
        format!(
            "while IFS= read -r line; do case \"$line\" in \"PublicKey = \"*) printf '%s\\t1700000000\\n' \"${{line#PublicKey = }}\";; esac; done < {}",
            conf.display()
        )
    } else {
        String::new()
    };
    executable(
        &stub,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = show ]; then\n{show}\nexit 0\nfi\necho \"$@\" >> {}\nexit 0\n",
            dir.join("wg-calls.txt").display()
        ),
    );
    stub
}

fn wg_calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("wg-calls.txt")).unwrap_or_default()
}

struct Desk {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    conf: PathBuf,
    before: String,
    host: DeskHost,
}

fn desk(handshakes: bool) -> Desk {
    let tmp = installer_fixture::scratch().unwrap();
    let dir = installer_fixture::relative(tmp.path());
    render_config(&dir);
    let conf = dir.join("wg0.conf");
    let before = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}",
        tunneld::wg_enroll::render_peer_block("OLDPEER=", 2, "10.7.0", "phone", 1_700_000_000_000)
    );
    std::fs::write(&conf, &before).unwrap();
    let stub = wg_stub(&dir, &conf, handshakes);
    let config_path = dir.join("tunneld.toml");
    let host = DeskHost {
        cfg: tunneld::config::Config::load(&config_path).unwrap(),
        config_path,
        wg_conf: conf.clone(),
        wg_command: stub.display().to_string(),
        updated_command: dir.join("updated-stub.sh").display().to_string(),
    };
    Desk {
        _tmp: tmp,
        dir,
        conf,
        before,
        host,
    }
}

/// The config with the trailing blank lines a removed block leaves behind
/// (`proto::wg_conf::remove_peer_block` keeps the separator above it), which
/// `wg-quick` reads exactly as it reads the file without them.
fn settled(text: &str) -> &str {
    text.trim_end()
}

/// Adding then removing a peer leaves `wg0.conf` as it was, takes
/// that one key off the interface, and never touches the peer already there.
#[test]
fn a_peer_added_and_removed_by_key_leaves_the_config_as_it_was() {
    let d = desk(false);
    let peer = d.host.add_peer("iPad").unwrap();
    assert_eq!(peer.address, "10.7.0.3");
    let added = std::fs::read_to_string(&d.conf).unwrap();
    assert!(added.contains(&peer.public_key) && added.contains("# iPad"));

    d.host.remove_peer(&peer.public_key).unwrap();
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
    let calls = wg_calls(&d.dir);
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec![
            format!("set wg0 peer {} allowed-ips 10.7.0.3/32", peer.public_key),
            format!("set wg0 peer {} remove", peer.public_key),
        ]
    );
}

/// The finishing command names the key, the config, and a non-default
/// `wg0.conf`, with `sudo`.
#[test]
fn the_finishing_command_names_the_key_and_the_files() {
    let d = desk(false);
    assert_eq!(
        d.host.finishing_command("KEY="),
        format!(
            "sudo tunneld wg-revoke --config {} --wg-conf {} --peer KEY=",
            d.dir.join("tunneld.toml").display(),
            d.conf.display()
        )
    );
}

/// The handshake is read through `wg show`, for the exact key.
#[test]
fn the_handshake_is_read_through_wg_show() {
    let d = desk(true);
    assert_eq!(d.host.latest_handshake("OLDPEER=").unwrap(), 1_700_000_000);
    assert_eq!(d.host.latest_handshake("NOBODY=").unwrap(), 0);
}

/// The addresses come from the config, and an unspecified listen address is
/// the server's own tunnel address.
#[test]
fn the_addresses_come_from_the_config() {
    let mut d = desk(false);
    assert_eq!(d.host.ca_url(), "http://10.7.0.1:8080/ca.crt");
    assert_eq!(d.host.app_url(), "https://10.7.0.1:8443");
    d.host.cfg.https_listen = "0.0.0.0:8443".into();
    assert_eq!(d.host.app_url(), "https://10.7.0.1:8443");
}

/// The updater is run as a command; its refusal comes back in its own words.
#[test]
fn the_updater_is_asked_and_its_refusal_is_its_own_words() {
    let d = desk(false);
    executable(
        &d.dir.join("updated-stub.sh"),
        "#!/bin/sh\nif [ \"$1\" = list ]; then printf 'candidates awaiting `trust`:\\n  ab12cd34\\n'; exit 0; fi\n\
         echo 'Error: no candidate named ffffffff' >&2\nexit 1\n",
    );
    assert_eq!(
        tunneld::add_device::listed_candidates(&d.host.updater_list().unwrap()),
        vec!["ab12cd34".to_string()]
    );
    assert_eq!(
        d.host.updater_trust("ffffffff"),
        Err("no candidate named ffffffff".to_string())
    );
    let mut missing = desk(false);
    missing.host.updated_command = d.dir.join("not-there").display().to_string();
    assert!(missing.host.updater_list().is_err());
}

/// A second writer of `wg0.conf` waits for the first: an `add-device` whose
/// step 2 starts while another holds the lock adds nothing until it is
/// released, so two runs cannot hand out one address.
#[test]
fn a_second_add_device_waits_for_the_lock() {
    let d = Arc::new(desk(false));
    let held = tunel_wg_helper::wg_lock::try_hold(&d.conf).expect("the lock is free");

    let (tx, rx) = std::sync::mpsc::channel();
    let racer = Arc::clone(&d);
    std::thread::spawn(move || {
        let _ = tx.send(
            racer
                .host
                .add_peer("iPad")
                .map(|p| p.address)
                .map_err(|e| e.to_string()),
        );
    });
    proto::testing::window(
        proto::testing::WAIT,
        "an enrolment that ignores the lock appends inside this",
    );
    assert!(
        rx.try_recv().is_err(),
        "the enrolment finished under another's lock"
    );
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
    assert_eq!(wg_calls(&d.dir), "");

    drop(held);
    let address = proto::testing::wait("the enrolment once the lock is free", || {
        match rx.try_recv() {
            Ok(done) => done.map(Some),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    });
    assert_eq!(address, "10.7.0.3");
}

/// The binary, with output read as it arrives.
struct Run {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    out: Arc<Mutex<String>>,
    reader: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

/// A run that fails its test must not outlive it.
impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Run {
    fn start(d: &Desk) -> Run {
        Run::start_with(d, &[])
    }

    /// The command is the leader of a process group of its own, as a
    /// command run at a terminal is, so `ctrl_c_to_group` reaches it and
    /// every child left in its group exactly as a keypress would.
    fn start_with(d: &Desk, extra: &[&str]) -> Run {
        use std::os::unix::process::CommandExt as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_tunneld"))
            .process_group(0)
            .arg("add-device")
            .args(extra)
            .arg("--config")
            .arg(&d.host.config_path)
            .arg("--wg-conf")
            .arg(&d.conf)
            .arg("--wg-command")
            .arg(&d.host.wg_command)
            .arg("--updated-command")
            .arg(&d.host.updated_command)
            .env("PATH", d.dir.join("no-bins"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn add-device");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let out = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&out);
        let reader = std::thread::spawn(move || -> std::io::Result<()> {
            for line in BufReader::new(stdout).lines() {
                let line = line?;
                let mut s = sink.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
            Ok(())
        });
        Run {
            child,
            stdin: Some(stdin),
            out,
            reader: Some(reader),
        }
    }

    fn type_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn wait_for(&mut self, text: &str) {
        let out = Arc::clone(&self.out);
        proto::testing::wait_past(
            proto::testing::PROCESS_START,
            &format!("{text:?} on the terminal"),
            || {
                let seen = out.lock().unwrap().clone();
                Ok(seen.contains(text).then_some(()))
            },
        );
    }

    /// End of input: the terminal closed.
    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// SIGINT to the whole process group, which is what Ctrl-C at a terminal
    /// does: every process in the foreground group gets it.
    fn ctrl_c_to_group(&self) {
        let rc = unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGINT) };
        assert_eq!(rc, 0);
    }

    fn ctrl_c(&self) {
        let rc = unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGINT) };
        assert_eq!(rc, 0);
    }

    fn finish(mut self) -> (std::process::ExitStatus, String) {
        let status =
            proto::testing::wait_past(proto::testing::PROCESS_START, "add-device to exit", || {
                self.child.try_wait().map_err(|e| e.to_string())
            });
        let out = Arc::clone(&self.out);
        let reader = self.reader.as_ref().expect("stdout reader is present");
        proto::testing::try_wait("the stdout reader to finish", || {
            let observed = reader.is_finished().then_some(());
            Ok(observed)
        })
        .unwrap_or_else(|failure| {
            panic!(
                "{failure}; status={status:?}; output={}",
                out.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            )
        });
        self.reader
            .take()
            .expect("stdout reader is present")
            .join()
            .unwrap_or_else(|_| {
                panic!(
                    "stdout reader panicked; status={status:?}; output={}",
                    out.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                )
            })
            .unwrap_or_else(|error| {
                panic!(
                    "reading stdout: {error}; status={status:?}; output={}",
                    out.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                )
            });
        let text = out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        (status, text)
    }
}

/// Ctrl-C while the command waits for the handshake: the real handler, the
/// real removal, the config back as it was, and G8.
#[test]
fn ctrl_c_while_waiting_for_the_handshake_removes_the_new_peer() {
    let d = desk(false);
    let mut run = Run::start(&d);
    run.wait_for("Step 1 of 6. Name.");
    run.type_line("iPad");
    run.wait_for("Waiting for the device to connect…");
    run.ctrl_c();
    let (status, out) = run.finish();
    assert!(!status.success(), "status={status:?}; output={out}");
    assert!(
        out.ends_with("Stopped. The WireGuard entry for this device was removed.\n"),
        "status={status:?}\n{out}"
    );
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
    let calls = wg_calls(&d.dir);
    let added: Vec<&str> = calls.lines().collect();
    assert_eq!(added.len(), 2, "{calls}");
    let key = added[0].split(' ').nth(3).unwrap();
    assert_eq!(added[1], format!("set wg0 peer {key} remove"));
}

/// Ctrl-C at the code, over the real `admin.sock` protocol: the session is
/// opened with the new peer's address and the name, closed on the stop, and
/// only then is the peer removed.
#[test]
fn ctrl_c_at_the_code_closes_the_session_over_the_socket_then_removes_the_peer() {
    let d = desk(true);
    let socket = d.host.cfg.admin_socket_path();
    assert!(
        socket.is_relative(),
        "socket path must be relative: {socket:?}"
    );
    // The dry-run installer renders the config without making its state
    // directory, which is where the socket is derived.
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let heard = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let log = Arc::clone(&heard);
    let calls_file = d.dir.join("wg-calls.txt");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let answer = if req.get("open_pairing").is_some() {
                serde_json::json!({ "session": "s1" })
            } else {
                // The peer must still be there when the session is closed.
                let calls = std::fs::read_to_string(&calls_file).unwrap_or_default();
                assert!(
                    !calls.contains("remove"),
                    "removed before the close: {calls}"
                );
                serde_json::json!({ "closed": "cancelled" })
            };
            log.lock().unwrap().push(req);
            let mut w = stream;
            writeln!(w, "{answer}").unwrap();
        }
    });

    let mut run = Run::start(&d);
    run.wait_for("Step 1 of 6. Name.");
    run.type_line("iPad");
    run.wait_for("Connected.");
    run.type_line("");
    run.wait_for("Step 4 of 6. App.");
    run.type_line("");
    run.wait_for("Type the code shown in your device's Tunel app:");
    run.ctrl_c();
    let (status, out) = run.finish();
    assert!(!status.success(), "status={status:?}; output={out}");
    assert!(
        out.ends_with("Stopped. The WireGuard entry for this device was removed.\n"),
        "status={status:?}\n{out}"
    );
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 2, "{heard:?}");
    assert_eq!(
        heard[0],
        serde_json::json!({ "open_pairing": { "peer_ip": "10.7.0.3", "name": "iPad", "ttl_ms": 900_000 } })
    );
    assert_eq!(
        heard[1],
        serde_json::json!({ "close_pairing": { "session": "s1" } })
    );
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
}

/// Ctrl-C reaches the whole foreground group, and the command's children must
/// not be in it. Here the keypress lands while a slow `tunel-updated list` is
/// running under `--key-only`. The list completes, and the stop is honoured
/// as a stop at the next question. A child killed by the same keypress would
/// read as the updater failing, and its words would be printed instead.
#[test]
fn ctrl_c_during_a_child_command_is_a_stop_not_its_failure() {
    let d = desk(false);
    let fifo = d.dir.join("release");
    let path = std::ffi::CString::new(fifo.display().to_string()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let started = d.dir.join("list-started");
    // The marker certifies the child has a readable FIFO descriptor, so the
    // release can buffer before read.
    executable(
        std::path::Path::new(&d.host.updated_command),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = list ]; then\nexec 3<> {}\n: > {}\nread x <&3\n\
             printf 'candidates awaiting `trust`:\\n  none\\n'\nexit 0\nfi\nexit 1\n",
            fifo.display(),
            started.display()
        ),
    );

    let run = Run::start_with(&d, &["--key-only"]);
    proto::testing::wait_past(
        proto::testing::PROCESS_START,
        "the stub list to be running",
        || Ok(started.exists().then_some(())),
    );
    run.ctrl_c_to_group();
    // Release the list. A stub the keypress killed has no reader on the pipe,
    // so the open is non-blocking and its failure is ignored.
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Ok(mut w) = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
        {
            let _ = writeln!(w, "go");
        }
    }
    let (status, out) = run.finish();
    assert!(!status.success(), "status={status:?}; output={out}");
    assert!(
        out.ends_with("Set one up now? (yes/no)\nStopped.\n"),
        "the stop was not honoured as a stop: status={status:?}\n{out}"
    );
}

/// Ctrl-C while the approve request is in flight, over the real socket. The
/// approve answers a wrong code, and the stop is then honoured at the next
/// question: the session is closed and the peer removed.
#[test]
fn ctrl_c_during_the_approve_call_is_honoured_after_it() {
    let d = desk(true);
    let socket = d.host.cfg.admin_socket_path();
    assert!(
        socket.is_relative(),
        "socket path must be relative: {socket:?}"
    );
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let heard = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let pid = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let (log, target) = (Arc::clone(&heard), Arc::clone(&pid));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let answer = if req.get("open_pairing").is_some() {
                serde_json::json!({ "session": "s1" })
            } else if req.get("approve_pairing").is_some() {
                // The keypress lands while this request is being answered.
                let pid = target.load(std::sync::atomic::Ordering::SeqCst);
                assert_eq!(unsafe { libc::kill(-pid, libc::SIGINT) }, 0);
                serde_json::json!({ "refused": "wrong_code", "tries_left": 2 })
            } else {
                serde_json::json!({ "closed": "cancelled" })
            };
            log.lock().unwrap().push(req);
            let mut w = stream;
            writeln!(w, "{answer}").unwrap();
        }
    });

    let mut run = Run::start(&d);
    pid.store(run.child.id() as i32, std::sync::atomic::Ordering::SeqCst);
    run.wait_for("Step 1 of 6. Name.");
    run.type_line("iPad");
    run.wait_for("Connected.");
    run.type_line("");
    run.wait_for("Step 4 of 6. App.");
    run.type_line("");
    run.wait_for("Type the code shown in your device's Tunel app:");
    run.type_line("111111");
    let (status, out) = run.finish();
    assert!(!status.success(), "status={status:?}; output={out}");
    assert!(
        out.ends_with(
            "That code does not match. 2 tries left.\nType the code shown in your device's Tunel app:\n\
             Stopped. The WireGuard entry for this device was removed.\n"
        ),
        "status={status:?}\n{out}"
    );
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 3, "{heard:?}");
    assert!(heard[1].get("approve_pairing").is_some());
    assert_eq!(
        heard[2],
        serde_json::json!({ "close_pairing": { "session": "s1" } })
    );
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
}

/// End of input on the real terminal is a stop: the peer made in step 2 is
/// removed and G8 printed.
#[test]
fn end_of_input_on_the_terminal_is_a_stop() {
    let d = desk(true);
    let mut run = Run::start(&d);
    run.wait_for("Step 1 of 6. Name.");
    run.type_line("iPad");
    run.wait_for("Step 3 of 6. Certificate.");
    run.close_stdin();
    let (status, out) = run.finish();
    assert!(!status.success(), "status={status:?}; output={out}");
    assert!(
        out.ends_with("Stopped. The WireGuard entry for this device was removed.\n"),
        "status={status:?}\n{out}"
    );
    assert!(wg_calls(&d.dir).contains(" remove"));
    assert_eq!(
        settled(&std::fs::read_to_string(&d.conf).unwrap()),
        settled(&d.before)
    );
}

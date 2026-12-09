use proto::testing::{wait_past, window, PROCESS_START, WAIT};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tunel_cp::adapter::ShimToCp;

/// The test uses a fake harness emitting Claude Code record shapes for
/// deterministic coverage without paid model turns.
#[test]
fn shim_reports_session_id_traces_and_exit_then_forwards_user_messages() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");
    let diagnostic_path = dir.path().join("shim.log");
    let _diagnostics_on_failure = DiagnosticsOnFailure(diagnostic_path.clone());
    let diagnostics = std::fs::File::create(&diagnostic_path).unwrap();
    let mut child = Shim(
        std::process::Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
            .args(["--model-id", "m1"])
            .args(["--socket", sock.to_str().unwrap()])
            .args(["--dir", dir.path().to_str().unwrap()])
            .args(["--claude-bin", repo])
            .args(["--prompt", "do the thing"])
            .stderr(diagnostics)
            .spawn()
            .expect("spawn shim"),
    );

    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    let mut traces: Vec<serde_json::Value> = Vec::new();

    // Announce the resident id before harness output so inbound messages
    // can be routed even while the harness is silent.
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Hello { model_id } => assert_eq!(model_id, "m1"),
        other => panic!("expected the shim to announce itself first, got {other:?}"),
    }

    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::SessionStarted {
            model_id,
            session_id,
            ..
        } => {
            assert_eq!(model_id, "m1");
            assert_eq!(session_id, "fake-session-1");
        }
        other => panic!("expected session_started first, got {other:?}"),
    }

    // The init projects session registration, model state and its original
    // trace record. Model state belongs on the activity row. This fixture omits
    // a reported model, which must remain distinct from reporting no loaded model.
    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::HarnessModelState {
            model_id,
            available,
            ..
        } => {
            assert_eq!(model_id, "m1");
            assert!(
                !available.is_empty(),
                "a Claude shim offers a list; an empty one is read as no list at all"
            );
        }
        other => panic!("expected the harness model state, got {other:?}"),
    }

    // Session registration supplements the init trace rather than replacing it.
    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Trace { record, .. } => {
            assert_eq!(record["type"], "system");
            assert_eq!(record["subtype"], "init");
            traces.push(record);
        }
        other => panic!("expected a trace of the init record, got {other:?}"),
    }

    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Trace { record, .. } => {
            assert_eq!(record["type"], "unparsed");
            assert_eq!(record["raw"], "not json at all");
            traces.push(record);
        }
        other => panic!("expected a trace of the unparsed line, got {other:?}"),
    }

    // The shim asks for Claude's catalogue at spawn, after its first context
    // poll and before the prompt, and the fixture answers stdin in order. So
    // the catalogue is offered, by name, before the prompt's turn.
    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::HarnessModelState {
            available, entries, ..
        } => {
            assert_eq!(available.first().map(String::as_str), Some("opus"));
            assert_eq!(available.len(), entries.len());
            assert_eq!(entries[0].label, "Opus 5.5");
        }
        other => panic!("expected the catalogue's model state, got {other:?}"),
    }

    // The fixture echoes stdin to verify prompt delivery.
    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Trace { record, .. } => {
            assert_eq!(record["type"], "assistant");
            assert_eq!(record["saw_stdin"], "do the thing");
            traces.push(record);
        }
        other => panic!("expected a trace record, got {other:?}"),
    }

    writeln!(
        writer,
        "{}",
        serde_json::to_string(&serde_json::json!({ "op": "user_message", "text": "second turn" }))
            .unwrap()
    )
    .unwrap();
    writer.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Trace { record, .. } => {
            assert_eq!(record["saw_stdin"], "second turn");
            traces.push(record);
        }
        other => panic!("expected the second turn's trace, got {other:?}"),
    }

    // Trace the result's final output, cost and duration. The later process
    // exit event contains only the exit code.
    line.clear();
    reader.read_line(&mut line).unwrap();
    match serde_json::from_str::<ShimToCp>(&line).unwrap() {
        ShimToCp::Trace { record, .. } => {
            assert_eq!(record["type"], "result");
            traces.push(record);
        }
        other => panic!("expected a trace of the result record, got {other:?}"),
    }

    // The stdin writer can report `harness_input_unavailable` before the
    // process waiter reports `Exited`. Accept either scheduling without hiding
    // either event, and reject other unexpected intervening records.
    let mut saw_input_unavailable = false;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        match serde_json::from_str::<ShimToCp>(&line).unwrap() {
            ShimToCp::Exited { code, .. } => {
                assert_eq!(code, 0);
                break;
            }
            ShimToCp::Trace { record, .. }
                if record["type"] == "tunel"
                    && record["subtype"] == "harness_input_unavailable" =>
            {
                assert!(
                    !saw_input_unavailable,
                    "the closed harness input was reported twice"
                );
                saw_input_unavailable = true;
                traces.push(record);
            }
            other => panic!("expected exited or the closed-input trace, got {other:?}"),
        }
    }
    child.0.wait().unwrap();
    let diagnostics = std::fs::read_to_string(diagnostic_path).unwrap();
    assert!(
        diagnostics.lines().any(|line| line.contains("WARN")
            && line.contains("harness emitted a line that is not valid JSON:")),
        "{diagnostics}"
    );
    for line in diagnostics.lines().filter(|line| line.contains("WARN")) {
        assert!(
            line.contains("harness emitted a line that is not valid JSON:")
                && line.contains("not json at all"),
            "{diagnostics}"
        );
    }

    // The result is the trace's only source of final output, cost and duration.
    assert!(
        traces.iter().any(|record| record["type"] == "result"),
        "expected a traced record with type == \"result\", got {traces:?}"
    );
}

/// Kill and reap on panic too. A descendant inheriting captured stdout can
/// keep the test runner waiting for EOF after an assertion fails.
struct Shim(std::process::Child);

impl Drop for Shim {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The helper bounds accept by `PROCESS_START` so a shim that never connects
/// fails the test instead of blocking indefinitely.
fn accept_within(listener: &UnixListener, what: &str) -> UnixStream {
    listener.set_nonblocking(true).unwrap();
    let stream = wait_past(PROCESS_START, what, || match listener.accept() {
        Ok((stream, _)) => Ok(Some(stream)),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(format!("accept failed: {err}")),
    });
    listener.set_nonblocking(false).unwrap();
    stream.set_nonblocking(false).unwrap();
    stream
}

fn read_line_within(reader: &mut BufReader<UnixStream>) -> Option<String> {
    reader.get_ref().set_read_timeout(Some(WAIT)).unwrap();
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

/// Redial must recover idle residents after a control-plane restart. With
/// no harness output between turns, write failures alone cannot discover
/// the lost connection, and waiting for output would prevent user messages.
#[test]
fn an_idle_shim_is_reachable_again_after_the_control_plane_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let harness = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/idle-claude.sh");
    let _shim = Shim(
        std::process::Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
            .args(["--model-id", "m1"])
            .args(["--socket", sock.to_str().unwrap()])
            .args(["--dir", dir.path().to_str().unwrap()])
            .args(["--claude-bin", harness])
            .args(["--spool", dir.path().join("spool").to_str().unwrap()])
            .spawn()
            .expect("spawn shim"),
    );

    // Drop both the accepted connection and listener to model a control-plane
    // restart from the shim's perspective.
    {
        let stream = accept_within(&listener, "the shim to connect");
        let mut reader = BufReader::new(stream);
        let hello = read_line_within(&mut reader).expect("an announcement");
        assert!(hello.contains("hello"), "expected a Hello, got {hello:?}");
    }
    drop(listener);
    std::fs::remove_file(&sock).unwrap();

    // Leave the harness idle during the outage so reconnect cannot depend
    // on new harness output.
    window(Duration::from_millis(600), "the shim notices alone");

    let listener = UnixListener::bind(&sock).unwrap();
    let stream = accept_within(
        &listener,
        "the shim to come back to the restarted control plane",
    );
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    let hello = read_line_within(&mut reader).expect("an announcement");
    assert!(
        hello.contains("hello"),
        "expected the shim to re-announce itself, got {hello:?}"
    );

    writeln!(
        writer,
        "{}",
        serde_json::to_string(&serde_json::json!({ "op": "user_message", "text": "still there" }))
            .unwrap()
    )
    .unwrap();
    writer.flush().unwrap();

    let mut saw_reply = false;
    for _ in 0..8 {
        let Some(line) = read_line_within(&mut reader) else {
            break;
        };
        if line.contains("still there") {
            saw_reply = true;
            break;
        }
    }
    assert!(
        saw_reply,
        "the message never reached the harness on the reconnected socket"
    );
}

#[test]
fn the_user_message_line_is_the_shape_the_harness_reads() {
    let line = tunel_cp::adapter::user_message_line("hello");
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["role"], "user");
    assert_eq!(v["message"]["content"][0]["type"], "text");
    assert_eq!(v["message"]["content"][0]["text"], "hello");
}

/// The shim keeps the operator-origin annotation in the trace copy only. It
/// must not change the message sent to harness stdin.
#[test]
fn the_marker_reaches_the_trace_and_never_the_harness() {
    let line = tunel_cp::adapter::user_message_line("hello");
    assert!(
        !line.contains("tunel_origin"),
        "the harness's stdin takes no field of ours: {line}"
    );

    let record = tunel_cp::adapter::user_message_trace_value("hello");
    assert_eq!(record["tunel_origin"], "operator");
    assert_eq!(
        record["message"],
        tunel_cp::adapter::user_message_value("hello")["message"]
    );
}

/// The shim remains alive after its last write so the control plane can inspect
/// its peer process when reading the first message. An early exit would reject
/// even the trace explaining why a short-lived harness failed.
#[test]
fn a_shim_outlives_its_own_last_write() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    // An unexecutable harness exercises the short-lived failure path whose
    // reason must still be traced.
    let mut child = Shim(
        std::process::Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
            .args(["--model-id", "m1"])
            .args(["--socket", sock.to_str().unwrap()])
            .args(["--dir", dir.path().to_str().unwrap()])
            .args(["--claude-bin", "/nonexistent/harness"])
            .args(["--spool", dir.path().join("spool").to_str().unwrap()])
            .spawn()
            .expect("spawn shim"),
    );

    // Delay the first read to model a control plane that has not yet
    // verified the connecting process.
    let (stream, _) = listener.accept().unwrap();
    window(Duration::from_millis(120), "nobody reads the connection");

    assert!(
        child.0.try_wait().unwrap().is_none(),
        "the shim exited before the control plane read anything, so its records \
         would be refused and the reason the harness failed would be lost"
    );

    let mut reader = BufReader::new(stream);
    let mut saw_reason = false;
    for _ in 0..6 {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line.contains("harness_failed") && line.contains("/nonexistent/harness") {
            saw_reason = true;
        }
    }
    assert!(
        saw_reason,
        "the shim never reported why the harness could not run"
    );

    let _ = child.0.wait();
}

/// The socket includes sender credentials to verify readiness comes from the
/// shim pid.
struct NotifySocket {
    sock: std::os::unix::net::UnixDatagram,
}

impl NotifySocket {
    fn bind(path: &std::path::Path) -> Self {
        use std::os::fd::AsRawFd as _;
        let sock = std::os::unix::net::UnixDatagram::bind(path).unwrap();
        let on: libc::c_int = 1;
        // SAFETY: a valid socket and a c_int option value of the right size.
        let r = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                &on as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        assert_eq!(r, 0, "SO_PASSCRED");
        sock.set_nonblocking(true).unwrap();
        Self { sock }
    }

    fn queued(&self) -> Option<(String, i32)> {
        use std::os::fd::AsRawFd as _;
        let mut buf = [0u8; 256];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut cbuf = [0u64; 16];
        // SAFETY: every pointer refers to a live local buffer of the stated size.
        unsafe {
            let mut mh: libc::msghdr = std::mem::zeroed();
            mh.msg_iov = &mut iov;
            mh.msg_iovlen = 1;
            mh.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
            mh.msg_controllen = std::mem::size_of_val(&cbuf);
            let n = libc::recvmsg(self.sock.as_raw_fd(), &mut mh, 0);
            if n < 0 {
                return None;
            }
            let mut pid = 0;
            let mut c = libc::CMSG_FIRSTHDR(&mh);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_CREDENTIALS {
                    let cred: libc::ucred =
                        std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const libc::ucred);
                    pid = cred.pid;
                }
                c = libc::CMSG_NXTHDR(&mh, c);
            }
            Some((
                String::from_utf8_lossy(&buf[..n as usize]).into_owned(),
                pid,
            ))
        }
    }
}

fn notify_recording_harness(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let out = dir.join("harness-notify");
    let path = dir.join("record-notify.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) exit 0;; esac\nprintf '%s' \"${{NOTIFY_SOCKET:-unset}}\" > '{}'\n",
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn shim_with_notify(
    dir: &std::path::Path,
    harness: &std::path::Path,
    prompt_file: &std::path::Path,
    notify: &std::path::Path,
) -> std::process::Child {
    std::process::Command::new(env!("CARGO_BIN_EXE_tunel-resident"))
        .args(["--model-id", "m1"])
        .args(["--socket", dir.join("adapter.sock").to_str().unwrap()])
        .args(["--dir", dir.to_str().unwrap()])
        .args(["--claude-bin", harness.to_str().unwrap()])
        .args(["--prompt-file", prompt_file.to_str().unwrap()])
        .env("NOTIFY_SOCKET", notify)
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn shim")
}

/// The shim reports readiness from its own pid, which remains the unit's main
/// pid after sandbox exec. It reads the prompt first and hides the notify
/// socket from the harness so the harness cannot report readiness or change
/// unit state.
#[test]
fn the_shim_reports_ready_from_its_own_pid_and_hides_the_socket_from_its_harness() {
    let dir = tempfile::tempdir().unwrap();
    let _adapter = UnixListener::bind(dir.path().join("adapter.sock")).unwrap();
    let notify = NotifySocket::bind(&dir.path().join("notify"));
    let prompt = dir.path().join("prompt");
    std::fs::write(&prompt, "go").unwrap();
    let harness = notify_recording_harness(dir.path());

    let child = Shim(shim_with_notify(
        dir.path(),
        &harness,
        &prompt,
        &dir.path().join("notify"),
    ));
    let pid = child.0.id() as i32;

    let seen = wait_past(
        PROCESS_START,
        "the harness recorded its environment",
        || {
            // Redirection creates the file before writing it. Wait for nonempty
            // contents before checking the inherited environment.
            Ok(std::fs::read_to_string(dir.path().join("harness-notify"))
                .ok()
                .filter(|t| !t.is_empty()))
        },
    );
    assert_eq!(seen, "unset", "the harness inherited the notify socket");
    // Readiness precedes harness startup, so the datagram must already be queued.
    let (message, sender) = notify.queued().expect("the shim never reported ready");
    assert_eq!(message, "READY=1");
    assert_eq!(sender, pid, "ready came from another process than the shim");
}

/// The shim does not acknowledge a launch whose prompt cannot be read. Omitting
/// readiness lets the manager classify that start as failed.
#[test]
fn a_shim_that_cannot_read_its_prompt_never_reports_ready() {
    let dir = tempfile::tempdir().unwrap();
    let _adapter = UnixListener::bind(dir.path().join("adapter.sock")).unwrap();
    let notify = NotifySocket::bind(&dir.path().join("notify"));
    let harness = notify_recording_harness(dir.path());

    let mut child = shim_with_notify(
        dir.path(),
        &harness,
        &dir.path().join("no-such-prompt"),
        &dir.path().join("notify"),
    );
    let status = child.wait().unwrap();
    assert!(!status.success(), "the shim carried on without its prompt");
    assert_eq!(
        notify.queued(),
        None,
        "an unreadable prompt was reported ready"
    );
    assert!(
        !dir.path().join("harness-notify").exists(),
        "the harness ran"
    );
}

struct DiagnosticsOnFailure(std::path::PathBuf);
impl Drop for DiagnosticsOnFailure {
    fn drop(&mut self) {
        if std::thread::panicking() {
            match std::fs::read_to_string(&self.0) {
                Ok(log) => eprintln!("shim diagnostics ({}):\n{log}", self.0.display()),
                Err(error) => eprintln!(
                    "shim diagnostics unreadable ({}): {error}",
                    self.0.display()
                ),
            }
        }
    }
}

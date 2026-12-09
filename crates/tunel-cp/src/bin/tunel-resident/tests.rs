use super::*;
use proto::harness::Harness;
use proto::testing::{wait, wait_past, window, PROCESS_START, WAIT};
use std::thread;

fn start_args(harness_bin: &str) -> harness::StartArgs {
    harness::StartArgs {
        model_id: "tunel-abcd".into(),
        dir: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        harness_bin: harness_bin.into(),
        mcp_enabled: false,
        claude_correlated_echo_acceptance_enabled: false,
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_revision: None,
    }
}

/// Accepts the next connection on `listener` within the wait bound. A shim
/// that never dials fails the test with `what` instead of hanging it.
fn accept(listener: &std::os::unix::net::UnixListener, what: &str) -> UnixStream {
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let stream = wait(what, || match listener.accept() {
        Ok((stream, _)) => Ok(Some(stream)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e.to_string()),
    });
    stream.set_nonblocking(false).expect("blocking stream");
    stream
}

/// It reads line by line rather than to end of stream, because the shim keeps
/// its end open and a read to EOF would never return. The read timeout makes a
/// missing message fail the test instead of blocking it.
fn lines_from(stream: UnixStream, want: usize) -> Vec<ShimToCp> {
    stream.set_read_timeout(Some(WAIT)).expect("read timeout");
    let mut reader = BufReader::new(stream);
    let mut out = Vec::new();
    for _ in 0..want {
        let mut line = String::new();
        let read = reader.read_line(&mut line).unwrap_or_else(|err| {
            panic!(
                "waiting for message {} of {want}, having read {out:?}: {err}",
                out.len() + 1
            )
        });
        assert!(
            read > 0,
            "the shim closed after {} of {want} messages",
            out.len()
        );
        out.push(serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line}: {e}")));
    }
    out
}

struct ChannelSink(mpsc::Sender<CpToShim>);

impl HarnessSink for ChannelSink {
    fn deliver(&self, msg: &CpToShim) -> anyhow::Result<()> {
        self.0
            .send(msg.clone())
            .map_err(|err| anyhow::anyhow!("test sink receiver closed: {err}"))
    }
}

struct RefusingSink;

impl HarnessSink for RefusingSink {
    fn deliver(&self, _msg: &CpToShim) -> anyhow::Result<()> {
        anyhow::bail!("fixture refuses resident messages")
    }
}

fn disk_id(instance: u64, episode: u64, attempt: u64) -> String {
    tunel_cp::adapter::DiskNoticeId {
        instance,
        filesystem: "8:1".into(),
        episode,
        attempt,
    }
    .encode()
}
fn disk_outcome(id: &str, outcome: ResidentMessageOutcome) -> ShimToCp {
    ShimToCp::ResidentMessageOutcome {
        model_id: "resident".into(),
        message_id: id.into(),
        request_id: id.into(),
        outcome,
    }
}

#[test]
fn disk_receipts_replace_semantic_history_and_only_retry_an_explicit_refusal() {
    let receipts = OutcomeReceipts::default();
    let reader = receipts.reader();
    let mut disk = receipts.disk.lock().unwrap();
    let first = disk_id(1, 1, 1);
    assert!(matches!(
        disk.begin(&first, &first, reader.generation),
        DiskAdmission::Forward
    ));
    assert!(matches!(
        disk.begin(&first, &first, reader.generation),
        DiskAdmission::Pending
    ));
    disk.complete(&disk_outcome(
        &first,
        ResidentMessageOutcome::Refused {
            detail: "turn ended".into(),
        },
    ));
    assert!(matches!(
        disk.begin(&first, &first, reader.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
    let retry = disk_id(1, 1, 2);
    assert!(matches!(
        disk.begin(&retry, &retry, reader.generation),
        DiskAdmission::Forward
    ));
    disk.complete(&disk_outcome(
        &first,
        ResidentMessageOutcome::HarnessAccepted,
    ));
    assert!(
        matches!(
            disk.begin(&retry, &retry, reader.generation),
            DiskAdmission::Pending
        ),
        "an old outcome settled the retry"
    );
    disk.complete(&disk_outcome(&retry, ResidentMessageOutcome::Delivered));
    assert!(matches!(
        disk.begin(&retry, &retry, reader.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Delivered)
    ));
    let invalid_retry = disk_id(1, 1, 3);
    assert!(matches!(
        disk.begin(&invalid_retry, &invalid_retry, reader.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
    for episode in 2..3000 {
        let id = disk_id(1, episode, episode + 2);
        assert!(matches!(
            disk.begin(&id, &id, reader.generation),
            DiskAdmission::Forward
        ));
        disk.complete(&disk_outcome(&id, ResidentMessageOutcome::Delivered));
    }
    assert_eq!(
        disk.latest.len(),
        1,
        "receipt storage grew with the warning lifetime count"
    );
    assert!(matches!(
        disk.begin(&first, &first, reader.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
}

#[test]
fn old_reader_and_outcome_cannot_replace_a_new_control_plane_receipt() {
    let receipts = OutcomeReceipts::default();
    let old = receipts.reader();
    let first = disk_id(1, 1, 1);
    assert!(matches!(
        receipts
            .disk
            .lock()
            .unwrap()
            .begin(&first, &first, old.generation),
        DiskAdmission::Forward
    ));
    let new = receipts.reader();
    let second = disk_id(2, 1, 1);
    let mut disk = receipts.disk.lock().unwrap();
    assert!(matches!(
        disk.begin(&second, &second, new.generation),
        DiskAdmission::Forward
    ));
    let delayed = disk_id(1, 999, 999);
    assert!(matches!(
        disk.begin(&delayed, &delayed, old.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
    disk.defer_to_link(&disk_outcome(&first, ResidentMessageOutcome::Delivered));
    assert!(disk.pending_outcomes("resident").is_empty());
    assert!(matches!(
        disk.begin(&second, &second, new.generation),
        DiskAdmission::Pending
    ));
    let stale_same_reader = disk_id(1, 1000, 1000);
    assert!(matches!(
        disk.begin(&stale_same_reader, &stale_same_reader, new.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
    disk.defer_to_link(&disk_outcome(&second, ResidentMessageOutcome::Delivered));
    disk.forwarded(&disk_outcome(&first, ResidentMessageOutcome::Delivered));
    assert_eq!(disk.pending_outcomes("resident").len(), 1);
    disk.forwarded(&disk_outcome(&second, ResidentMessageOutcome::Delivered));
    assert!(disk.pending_outcomes("resident").is_empty());
    assert!(matches!(
        disk.begin(&second, &second, new.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Delivered)
    ));
    drop(disk);
    let fresh = OutcomeReceipts::default();
    let reader = fresh.reader();
    assert!(
        matches!(
            fresh
                .disk
                .lock()
                .unwrap()
                .begin(&second, &second, reader.generation),
            DiskAdmission::Forward
        ),
        "a restarted shim has a new sink lifetime"
    );
}

#[test]
fn malformed_disk_correlations_are_refused_without_touching_the_sink() {
    let (cp, shim) = UnixStream::pair().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        read_control_plane(
            shim,
            Arc::new(ChannelSink(tx)),
            "resident".into(),
            Default::default(),
            Arc::new(Mutex::new(())),
            OutcomeReceipts::default().reader(),
        )
    });
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let mut cp = BufReader::new(cp);
    for (id, request_id) in [
        ("disk-warning:", "disk-warning:"),
        ("disk-warning:broken", "disk-warning:broken"),
        (
            "disk-warning:0000000000000001:383a31:0:1",
            "disk-warning:0000000000000001:383a31:0:1",
        ),
        (
            "disk-warning:0000000000000001:383a31:1:1",
            "disk-warning:0000000000000001:383a31:1:2",
        ),
    ] {
        writeln!(
            cp.get_mut(),
            "{}",
            serde_json::to_string(&CpToShim::ResidentMessage {
                message_id: id.into(),
                request_id: request_id.into(),
                text: "must not reach a harness".into()
            })
            .unwrap()
        )
        .unwrap();
        let mut line = String::new();
        cp.read_line(&mut line).unwrap();
        assert!(matches!(
            serde_json::from_str::<ShimToCp>(&line).unwrap(),
            ShimToCp::ResidentMessageOutcome {
                outcome: ResidentMessageOutcome::Refused { .. },
                ..
            }
        ));
    }
    assert!(rx.try_recv().is_err());
    let ordinary = CpToShim::ResidentMessage {
        message_id: "coordinator-id".into(),
        request_id: "ordinary-request".into(),
        text: "unchanged coordinator input".into(),
    };
    for _ in 0..2 {
        writeln!(
            cp.get_mut(),
            "{}",
            serde_json::to_string(&ordinary).unwrap()
        )
        .unwrap();
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            ordinary,
            "ordinary correlations must not enter disk replay handling"
        );
    }
    drop(cp);
    reader.join().unwrap();
}

#[test]
fn an_explicit_sink_refusal_replays_for_the_old_id_but_a_new_attempt_reaches_the_sink() {
    struct RefuseAndRecord(mpsc::Sender<CpToShim>);
    impl HarnessSink for RefuseAndRecord {
        fn deliver(&self, message: &CpToShim) -> anyhow::Result<()> {
            self.0.send(message.clone()).unwrap();
            anyhow::bail!("fixture refuses");
        }
    }
    let (cp, shim) = UnixStream::pair().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused.sock"));
    let mut link = Link::new(&args, None);
    link.model_id = "resident".into();
    link.sock = Some(shim.try_clone().unwrap());
    let receipts = link.receipts.reader();
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let mut cp = BufReader::new(cp);
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        read_control_plane(
            shim,
            Arc::new(RefuseAndRecord(tx)),
            "resident".into(),
            Default::default(),
            Arc::new(Mutex::new(())),
            receipts,
        )
    });
    let first = disk_id(1, 1, 1);
    let retry = disk_id(1, 1, 2);
    for id in [&first, &first, &retry] {
        let message = CpToShim::ResidentMessage {
            message_id: id.clone(),
            request_id: id.clone(),
            text: "filesystem warning".into(),
        };
        writeln!(cp.get_mut(), "{}", serde_json::to_string(&message).unwrap()).unwrap();
        wait(
            "reader's actual refused outcome is cached for the Link",
            || {
                Ok(link
                    .receipts
                    .disk
                    .lock()
                    .unwrap()
                    .latest
                    .get("8:1")
                    .filter(|entry| entry.id.encode() == *id && entry.outcome.is_some())
                    .map(|_| ()))
            },
        );
        link.drain().unwrap();
        let mut line = String::new();
        cp.read_line(&mut line).unwrap();
        assert!(matches!(
            serde_json::from_str::<ShimToCp>(&line).unwrap(),
            ShimToCp::ResidentMessageOutcome {
                outcome: ResidentMessageOutcome::Refused { .. },
                ..
            }
        ));
    }
    drop(cp);
    reader.join().unwrap();
    let handled = rx
        .try_iter()
        .map(|m| match m {
            CpToShim::ResidentMessage { message_id, .. } => message_id,
            _ => unreachable!(),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        handled,
        vec![first, retry],
        "a cached refusal must not forward its old ID again or suppress the later retry"
    );
}

#[test]
fn disk_receipts_keep_a_deferred_terminal_outcome_until_the_current_link_write_succeeds() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused.sock"));
    let mut link = Link::new(&args, None);
    link.model_id = "resident".into();
    let reader = link.receipts.reader();
    let id = disk_id(1, 1, 1);
    let outcome = disk_outcome(
        &id,
        ResidentMessageOutcome::Refused {
            detail: "turn ended".into(),
        },
    );
    {
        let mut disk = link.receipts.disk.lock().unwrap();
        assert!(matches!(
            disk.begin(&id, &id, reader.generation),
            DiskAdmission::Forward
        ));
        disk.defer_to_link(&outcome);
    }
    let (old_cp, old_shim) = UnixStream::pair().unwrap();
    old_cp.shutdown(std::net::Shutdown::Both).unwrap();
    drop(old_cp);
    link.sock = Some(old_shim);
    assert!(link.drain().is_err());
    assert_eq!(
        link.receipts
            .disk
            .lock()
            .unwrap()
            .pending_outcomes("resident"),
        vec![outcome.clone()]
    );
    let (cp, shim) = UnixStream::pair().unwrap();
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let mut cp = BufReader::new(cp);
    link.sock = Some(shim);
    link.drain().unwrap();
    let mut line = String::new();
    cp.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<ShimToCp>(&line).unwrap(), outcome);
    assert!(link
        .receipts
        .disk
        .lock()
        .unwrap()
        .pending_outcomes("resident")
        .is_empty());
    link.drain().unwrap();
    cp.get_ref().set_nonblocking(true).unwrap();
    assert_eq!(
        cp.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn disk_receipts_bound_distinct_filesystems_without_exhausting_known_filesystem_episodes() {
    let receipts = OutcomeReceipts::default();
    let reader = receipts.reader();
    let mut disk = receipts.disk.lock().unwrap();
    let id = |filesystem: String, episode| {
        tunel_cp::adapter::DiskNoticeId {
            instance: 1,
            filesystem,
            episode,
            attempt: 1,
        }
        .encode()
    };
    for n in 0..MAX_DISK_RECEIPT_FILESYSTEMS {
        let key = id(format!("device-{n}"), 1);
        assert!(matches!(
            disk.begin(&key, &key, reader.generation),
            DiskAdmission::Forward
        ));
    }
    let extra = id("one-more-device".into(), 1);
    assert!(matches!(
        disk.begin(&extra, &extra, reader.generation),
        DiskAdmission::Replay(ResidentMessageOutcome::Refused { .. })
    ));
    let next = id("device-0".into(), 2);
    assert!(matches!(
        disk.begin(&next, &next, reader.generation),
        DiskAdmission::Forward
    ));
    assert_eq!(disk.latest.len(), MAX_DISK_RECEIPT_FILESYSTEMS);
}

#[test]
fn a_blocked_old_reader_refusal_reaches_the_current_link_and_allows_a_same_epoch_retry() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tunel_cp::daemon::disk_guard::{DiskLevel, DiskState, FilesystemState};
    use tunel_cp::testing::{
        deliver_disk_notices, deliver_registered_shim_message, shim_epoch, CpBuilder,
    };
    struct BlockFirst {
        calls: AtomicUsize,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        barrier: mpsc::Sender<()>,
        accepted: mpsc::Sender<ShimToCp>,
    }
    impl HarnessSink for BlockFirst {
        fn deliver(&self, message: &CpToShim) -> anyhow::Result<()> {
            if let CpToShim::ResidentMessage {
                message_id,
                request_id,
                ..
            } = message
            {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.entered.send(()).unwrap();
                    self.release.lock().unwrap().recv().unwrap();
                    anyhow::bail!("old harness turn ended");
                }
                self.accepted
                    .send(ShimToCp::ResidentMessageOutcome {
                        model_id: "tunel-race".into(),
                        message_id: message_id.clone(),
                        request_id: request_id.clone(),
                        outcome: ResidentMessageOutcome::HarnessAccepted,
                    })
                    .unwrap();
            } else if matches!(message, CpToShim::UserMessage { .. }) {
                self.barrier.send(()).unwrap();
            }
            Ok(())
        }
    }
    struct ReleaseOnDrop(mpsc::Sender<()>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let cp = CpBuilder::new_temp();
    let id = cp.register_running("tunel-race");
    let state = DiskState {
        filesystems: vec![FilesystemState {
            device: "8:1".into(),
            path: "/".into(),
            total_bytes: 100,
            available_bytes: 15,
            level: DiskLevel::Warning,
            episode: 1,
        }],
    };
    let affected = BTreeMap::from([(id.clone(), BTreeSet::from(["8:1".into()]))]);
    let first_wire = cp.connect_shim(&id);
    first_wire.set_read_timeout(Some(WAIT)).unwrap();
    let mut first_wire = BufReader::new(first_wire);
    let socket = cp.dir.path().join("race.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut args = args_for_link(cp.dir.path(), &socket);
    args.model_id = id.clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release = ReleaseOnDrop(release_tx);
    let (barrier_tx, barrier_rx) = mpsc::channel();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let sink = Arc::new(BlockFirst {
        calls: AtomicUsize::new(0),
        entered: entered_tx,
        release: Mutex::new(release_rx),
        barrier: barrier_tx,
        accepted: accepted_tx,
    });
    let mut link = Link::new(&args, Some(sink.clone()));
    let read_cp = |stream: &mut BufReader<UnixStream>| {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        serde_json::from_str::<CpToShim>(&line).unwrap()
    };
    let read_shim = |stream: &mut BufReader<UnixStream>| {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        serde_json::from_str::<ShimToCp>(&line).unwrap()
    };
    let write = |stream: &mut BufReader<UnixStream>, message: &CpToShim| {
        writeln!(
            stream.get_mut(),
            "{}",
            serde_json::to_string(message).unwrap()
        )
        .unwrap();
    };
    link.connect().unwrap();
    let first = accept(&listener, "old blocked reader connection");
    first.set_read_timeout(Some(WAIT)).unwrap();
    let mut first = BufReader::new(first);
    assert!(matches!(read_shim(&mut first), ShimToCp::Hello { .. }));
    deliver_disk_notices(&cp, &state, &affected);
    let original = read_cp(&mut first_wire);
    write(&mut first, &original);
    entered_rx.recv_timeout(WAIT).unwrap();
    first.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
    drop(first);
    let second_wire = cp.connect_shim(&id);
    second_wire.set_read_timeout(Some(WAIT)).unwrap();
    let mut second_wire = BufReader::new(second_wire);
    let epoch = shim_epoch(&cp, &id).unwrap();
    link.next_attempt = Instant::now();
    link.connect().unwrap();
    let second = accept(&listener, "replacement reader connection");
    second.set_read_timeout(Some(WAIT)).unwrap();
    let mut second = BufReader::new(second);
    assert!(matches!(read_shim(&mut second), ShimToCp::Hello { .. }));
    deliver_disk_notices(&cp, &state, &affected);
    assert_eq!(read_cp(&mut second_wire), original);
    write(&mut second, &original);
    write(
        &mut second,
        &CpToShim::UserMessage {
            text: "barrier".into(),
        },
    );
    barrier_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(sink.calls.load(Ordering::SeqCst), 1);
    drop(release);
    wait("old reader cached its actual sink refusal", || {
        Ok(link
            .receipts
            .disk
            .lock()
            .unwrap()
            .latest
            .get("8:1")
            .and_then(|entry| entry.outcome.as_ref())
            .map(|_| ()))
    });
    // In production the keeper thread drains the current `Link` every
    // interval. The test calls `drain` directly.
    link.drain().unwrap();
    let refusal = read_shim(&mut second);
    assert!(matches!(
        &refusal,
        ShimToCp::ResidentMessageOutcome {
            outcome: ResidentMessageOutcome::Refused { .. },
            ..
        }
    ));
    deliver_registered_shim_message(&cp.cp, refusal).unwrap();
    deliver_disk_notices(&cp, &state, &affected);
    let retry = read_cp(&mut second_wire);
    assert_ne!(
        retry, original,
        "explicit refusal must allow a new attempt ID"
    );
    assert_eq!(shim_epoch(&cp, &id), Some(epoch));
    write(&mut second, &retry);
    let accepted = accepted_rx.recv_timeout(WAIT).unwrap();
    link.send(&accepted);
    deliver_registered_shim_message(&cp.cp, read_shim(&mut second)).unwrap();
    // A duplicate of an answered notice must replay the stored outcome, not
    // reach the harness again.
    write(&mut second, &retry);
    assert_eq!(read_shim(&mut second), accepted);
    deliver_disk_notices(&cp, &state, &affected);
    second_wire.get_ref().set_nonblocking(true).unwrap();
    assert_eq!(
        second_wire.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        sink.calls.load(Ordering::SeqCst),
        2,
        "one refused input and one successful input only"
    );
    second.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
}

#[test]
fn a_disk_notice_reconnect_replays_the_lost_outcome_without_writing_harness_input_twice() {
    use std::process::{Command, Stdio};
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let args = args_for_link(dir.path(), &socket);
    let mut child = ChildGuard(
        Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let sink = harness::claude::Sink::recording_resident_sink(
        child.0.stdin.take().unwrap(),
        args.model_id.clone(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (input_tx, input_rx) = mpsc::channel();
    let output = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            input_tx.send(line.unwrap()).unwrap();
        }
    });
    let mut link = Link::new(&args, Some(sink.clone()));
    let read_message = |stream: &mut BufReader<UnixStream>| -> std::io::Result<ShimToCp> {
        let mut line = String::new();
        stream.read_line(&mut line)?;
        Ok(serde_json::from_str(&line).unwrap())
    };
    link.connect().unwrap();
    let first = accept(&listener, "first adapter connection");
    first.set_read_timeout(Some(WAIT)).unwrap();
    let mut first = BufReader::new(first);
    assert!(matches!(
        read_message(&mut first).unwrap(),
        ShimToCp::Hello { .. }
    ));
    let notice = CpToShim::ResidentMessage {
        message_id: "disk-warning:0000000000000001:383a31:1:1".into(),
        request_id: "disk-warning:0000000000000001:383a31:1:1".into(),
        text: "Please inspect the filesystem and avoid large writes.".into(),
    };
    writeln!(
        first.get_mut(),
        "{}",
        serde_json::to_string(&notice).unwrap()
    )
    .unwrap();
    let input = input_rx.recv_timeout(WAIT).unwrap();
    let input: serde_json::Value = serde_json::from_str(&input).unwrap();
    assert_eq!(
        input["message"]["content"][0]["text"],
        "Please inspect the filesystem and avoid large writes."
    );
    let outcome = wait("the real Claude sink's terminal write outcome", || {
        Ok(sink.take_resident_outcome())
    });
    // Redial while the receipt is still `Pending`. The test holds the sink's
    // outcome as if the source had not forwarded it yet.
    first.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
    drop(first);
    link.next_attempt = Instant::now();
    link.connect().unwrap();
    let second = accept(&listener, "replacement adapter connection");
    second.set_read_timeout(Some(WAIT)).unwrap();
    let mut second = BufReader::new(second);
    assert!(matches!(
        read_message(&mut second).unwrap(),
        ShimToCp::Hello { .. }
    ));
    writeln!(
        second.get_mut(),
        "{}",
        serde_json::to_string(&notice).unwrap()
    )
    .unwrap();
    let barrier = CpToShim::UserMessage {
        text: "disk-notice-reader-barrier".into(),
    };
    writeln!(
        second.get_mut(),
        "{}",
        serde_json::to_string(&barrier).unwrap()
    )
    .unwrap();
    let barrier_input = input_rx.recv_timeout(WAIT).unwrap();
    let barrier_input: serde_json::Value = serde_json::from_str(&barrier_input).unwrap();
    assert_eq!(
        barrier_input["message"]["content"][0]["text"], "disk-notice-reader-barrier",
        "the Pending duplicate reached the harness before the reader barrier"
    );
    link.send(&outcome);
    assert_eq!(read_message(&mut second).unwrap(), outcome);
    // The control plane also loses this confirmation, so an identical resend
    // must replay it.
    writeln!(
        second.get_mut(),
        "{}",
        serde_json::to_string(&notice).unwrap()
    )
    .unwrap();
    let replay = read_message(&mut second);
    second.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
    drop(second);
    drop(link);
    drop(sink);
    drop(child);
    output.join().unwrap();
    let extra_inputs = input_rx.try_iter().collect::<Vec<_>>();
    assert_eq!(
        extra_inputs.len(),
        0,
        "a surviving harness consumed the same disk-warning attempt twice: {extra_inputs:?}"
    );
    assert_eq!(
        replay.unwrap(),
        outcome,
        "reconnect must replay the cached terminal outcome"
    );
}

#[test]
fn accepted_spawn_outcome_is_deduplicated_and_acked_after_sink_delivery() {
    let (mut cp, shim) = UnixStream::pair().unwrap();
    let (sink_tx, sink_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        read_control_plane(
            shim,
            Arc::new(ChannelSink(sink_tx)),
            "parent-1".into(),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(())),
            OutcomeReceipts::default().reader(),
        )
    });
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let notice = CpToShim::SpawnOutcomeNotice {
        operation_id: "spawn-op-1".into(),
        result: tunel_cp::spawn::SpawnResult::Cancelled,
    };
    for _ in 0..2 {
        writeln!(cp, "{}", serde_json::to_string(&notice).unwrap()).unwrap();
    }
    let accepted = sink_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(accepted, notice);
    assert!(
        sink_rx.try_recv().is_err(),
        "duplicate notice reached the harness"
    );

    let mut reader_from_shim = BufReader::new(cp.try_clone().unwrap());
    for _ in 0..2 {
        let mut line = String::new();
        reader_from_shim.read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).unwrap(),
            ShimToCp::SpawnOutcomeAck {
                model_id: "parent-1".into(),
                operation_id: "spawn-op-1".into(),
            }
        );
    }
    drop(reader_from_shim);
    drop(cp);
    reader.join().unwrap();
}

#[test]
fn accepted_spawn_outcome_stays_deduplicated_across_reader_recreation() {
    let notice = CpToShim::SpawnOutcomeNotice {
        operation_id: "spawn-op-reconnect".into(),
        result: tunel_cp::spawn::SpawnResult::Cancelled,
    };
    let (sink_tx, sink_rx) = mpsc::channel();
    let accepted_outcomes = Arc::new(Mutex::new(std::collections::HashSet::new()));

    let (mut first_cp, first_shim) = UnixStream::pair().unwrap();
    let first_sink_tx = sink_tx.clone();
    let first_accepted_outcomes = Arc::clone(&accepted_outcomes);
    first_cp.set_read_timeout(Some(WAIT)).unwrap();
    let first_reader = thread::spawn(move || {
        read_control_plane(
            first_shim,
            Arc::new(ChannelSink(first_sink_tx)),
            "parent-reconnect".into(),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(())),
            OutcomeReceipts {
                spawn: first_accepted_outcomes,
                ..Default::default()
            }
            .reader(),
        )
    });
    writeln!(first_cp, "{}", serde_json::to_string(&notice).unwrap()).unwrap();
    assert_eq!(sink_rx.recv_timeout(WAIT).unwrap(), notice);
    let first_ack = {
        let mut reader = BufReader::new(first_cp.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<ShimToCp>(&line).unwrap()
    };
    assert_eq!(
        first_ack,
        ShimToCp::SpawnOutcomeAck {
            model_id: "parent-reconnect".into(),
            operation_id: "spawn-op-reconnect".into(),
        }
    );
    drop(first_cp);
    first_reader.join().unwrap();

    let (mut second_cp, second_shim) = UnixStream::pair().unwrap();
    let second_accepted_outcomes = Arc::clone(&accepted_outcomes);
    second_cp.set_read_timeout(Some(WAIT)).unwrap();
    let second_reader = thread::spawn(move || {
        read_control_plane(
            second_shim,
            Arc::new(ChannelSink(sink_tx)),
            "parent-reconnect".into(),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(())),
            OutcomeReceipts {
                spawn: second_accepted_outcomes,
                ..Default::default()
            }
            .reader(),
        )
    });
    writeln!(second_cp, "{}", serde_json::to_string(&notice).unwrap()).unwrap();
    let second_ack = {
        let mut reader = BufReader::new(second_cp.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<ShimToCp>(&line).unwrap()
    };
    assert_eq!(
        second_ack,
        ShimToCp::SpawnOutcomeAck {
            model_id: "parent-reconnect".into(),
            operation_id: "spawn-op-reconnect".into(),
        }
    );
    assert!(
        sink_rx.try_recv().is_err(),
        "reader recreation delivered an already accepted outcome again"
    );
    drop(second_cp);
    second_reader.join().unwrap();
}

#[test]
fn accepted_grant_outcome_is_deduplicated_and_acked_after_sink_delivery() {
    let (mut cp, shim) = UnixStream::pair().unwrap();
    let (sink_tx, sink_rx) = mpsc::channel();
    let accepted_grants = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let reader = thread::spawn({
        let accepted_grants = Arc::clone(&accepted_grants);
        move || {
            read_control_plane(
                shim,
                Arc::new(ChannelSink(sink_tx)),
                "owner-1".into(),
                Arc::new(Mutex::new(std::collections::HashMap::new())),
                Arc::new(Mutex::new(())),
                OutcomeReceipts {
                    grant: accepted_grants,
                    ..Default::default()
                }
                .reader(),
            )
        }
    });
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let notice = CpToShim::GrantOutcomeNotice {
        operation_id: "grant-op-1".into(),
        resolution: tunel_cp::grant::GrantResolution::DesiredRegistered,
    };
    for _ in 0..2 {
        writeln!(cp, "{}", serde_json::to_string(&notice).unwrap()).unwrap();
    }
    assert_eq!(sink_rx.recv_timeout(WAIT).unwrap(), notice);
    assert!(
        sink_rx.try_recv().is_err(),
        "duplicate notice reached the harness"
    );
    let mut reader_from_shim = BufReader::new(cp.try_clone().unwrap());
    for _ in 0..2 {
        let mut line = String::new();
        reader_from_shim.read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).unwrap(),
            ShimToCp::GrantOutcomeAck {
                model_id: "owner-1".into(),
                operation_id: "grant-op-1".into(),
            }
        );
    }
    drop(reader_from_shim);
    drop(cp);
    reader.join().unwrap();
}

fn args_for_link(dir: &std::path::Path, socket: &std::path::Path) -> Args {
    Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        socket.to_str().expect("socket path"),
        "--dir",
        dir.to_str().expect("working directory"),
        "--spool",
        dir.join("spool").to_str().expect("spool path"),
    ])
}

#[test]
fn an_early_mcp_connection_gets_its_reader_when_the_harness_sink_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind adapter");
    let args = args_for_link(dir.path(), &socket);
    let mut link = Link::new(&args, None);
    let (response_tx, response_rx) = mpsc::sync_channel(1);
    let waiter_identity = Arc::new(());
    link.mcp_waiters.lock().unwrap().insert(
        "bridge-pending".into(),
        McpWaiter {
            identity: waiter_identity,
            sender: response_tx,
        },
    );

    let (request_tx, request_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let peer = thread::spawn(move || {
        let stream = accept(&listener, "the shim to dial");
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        let mut request = String::new();
        reader.read_line(&mut hello).unwrap();
        reader.read_line(&mut request).unwrap();
        let decoded: ShimToCp = serde_json::from_str(&request).unwrap();
        assert!(
            matches!(decoded, ShimToCp::McpRequest { request_id, .. } if request_id == "bridge-pending")
        );
        request_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        let mut writer = stream;
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::McpResponse {
                request_id: "bridge-pending".into(),
                response: McpResponse::Unsupported {
                    detail: "temporary unsupported".into(),
                },
            })
            .unwrap()
        )
        .unwrap();
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::UserMessage {
                text: "still registered".into(),
            })
            .unwrap()
        )
        .unwrap();
    });

    link.send_mcp_request("bridge-pending", McpRequest::ListResidents)
        .unwrap();
    request_rx.recv_timeout(WAIT).unwrap();
    let (sink_tx, sink_rx) = mpsc::channel();
    // Production order: an MCP call can open the link while `start_harness`
    // is still running, before the sink is attached.
    link.attach_sink(Arc::new(ChannelSink(sink_tx)));
    release_tx.send(()).unwrap();

    let response = response_rx
        .recv_timeout(WAIT)
        .expect("the pending MCP response must be read on the existing connection");
    assert_eq!(
        response,
        McpResponse::Unsupported {
            detail: "temporary unsupported".into()
        }
    );
    assert_eq!(
        sink_rx.recv_timeout(WAIT).unwrap(),
        CpToShim::UserMessage {
            text: "still registered".into()
        }
    );
    peer.join().unwrap();
}

#[test]
fn a_disconnected_mcp_client_drops_only_its_waiter_and_keeps_the_shim_link() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind adapter");
    let args = args_for_link(dir.path(), &socket);
    let (sink_tx, sink_rx) = mpsc::channel();
    let link = Arc::new(Mutex::new(Link::new(
        &args,
        Some(Arc::new(ChannelSink(sink_tx))),
    )));
    let (request_tx, request_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let peer = thread::spawn(move || {
        let stream = accept(&listener, "the shim to dial");
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        let mut request = String::new();
        reader.read_line(&mut hello).unwrap();
        reader.read_line(&mut request).unwrap();
        request_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        let mut writer = stream;
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::McpResponse {
                request_id: "bridge-disconnect".into(),
                response: McpResponse::Unsupported {
                    detail: "late answer".into(),
                },
            })
            .unwrap()
        )
        .unwrap();
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::UserMessage {
                text: "link survived".into(),
            })
            .unwrap()
        )
        .unwrap();
    });

    let (mut client, server) = UnixStream::pair().unwrap();
    let server_link = Arc::clone(&link);
    let server_waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    let relay = thread::spawn(move || serve_mcp_client(server, server_link, server_waiters));
    let request = mcp::RelayRequest {
        request_id: "bridge-disconnect".into(),
        request: McpRequest::ListResidents,
    };
    serde_json::to_writer(&mut client, &request).unwrap();
    client.write_all(b"\n").unwrap();
    request_rx.recv_timeout(WAIT).unwrap();
    assert!(link.lock().unwrap().sock.is_some());
    assert!(link
        .lock()
        .unwrap()
        .mcp_waiters
        .lock()
        .unwrap()
        .contains_key("bridge-disconnect"));
    drop(client);

    wait("the disconnected waiter's entry to go", || {
        let link = link.lock().map_err(|e| e.to_string())?;
        let empty = link
            .mcp_waiters
            .lock()
            .map_err(|e| e.to_string())?
            .is_empty();
        Ok(empty.then_some(()))
    });
    release_tx.send(()).unwrap();
    assert_eq!(
        sink_rx.recv_timeout(WAIT).unwrap(),
        CpToShim::UserMessage {
            text: "link survived".into()
        }
    );
    assert!(link.lock().unwrap().sock.is_some());
    relay.join().unwrap();
    peer.join().unwrap();
}

#[test]
fn an_unanswered_valid_request_expires_its_waiter_and_client_slot_at_accept_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind adapter");
    let args = args_for_link(dir.path(), &socket);
    let (sink_tx, _sink_rx) = mpsc::channel();
    let link = Arc::new(Mutex::new(Link::new(
        &args,
        Some(Arc::new(ChannelSink(sink_tx))),
    )));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    let clients = Arc::new(AtomicUsize::new(0));
    let permit = McpRelayClientPermit::try_acquire(Arc::clone(&clients)).unwrap();

    let (adapter_request_tx, adapter_request_rx) = mpsc::sync_channel(1);
    let (release_peer_tx, release_peer_rx) = mpsc::sync_channel(1);
    let adapter_peer = thread::spawn(move || {
        let stream = accept(&listener, "the shim to dial");
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        let mut request = String::new();
        reader.read_line(&mut hello).unwrap();
        reader.read_line(&mut request).unwrap();
        let decoded: ShimToCp = serde_json::from_str(&request).unwrap();
        assert!(matches!(
            decoded,
            ShimToCp::McpRequest { request_id, .. } if request_id == "no-adapter-response"
        ));
        adapter_request_tx.send(()).unwrap();
        release_peer_rx.recv().unwrap();
        // The peer stays silent until after the relay deadline. This late
        // response only lets an implementation that leaks the waiter finish
        // cleanly after the assertions have detected the leak.
        let mut writer = stream;
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::McpResponse {
                request_id: "no-adapter-response".into(),
                response: McpResponse::Unsupported {
                    detail: "post-deadline test cleanup".into(),
                },
            })
            .unwrap()
        )
        .unwrap();
        drop(reader);
    });

    let (mut client, server) = UnixStream::pair().unwrap();
    // A shortened relay accept deadline, passed to the code under test. The
    // test does not wait on it.
    let started = Instant::now();
    let deadline = started + Duration::from_millis(180);
    let (handler_done_tx, handler_done_rx) = mpsc::sync_channel(1);
    let handler_waiters = Arc::clone(&waiters);
    let handler = thread::spawn(move || {
        serve_mcp_client_admitted_until(server, link, handler_waiters, permit, deadline);
        handler_done_tx.send(()).unwrap();
    });
    let request = mcp::RelayRequest {
        request_id: "no-adapter-response".into(),
        request: McpRequest::ListResidents,
    };
    serde_json::to_writer(&mut client, &request).unwrap();
    client.write_all(b"\n").unwrap();
    adapter_request_rx
        .recv_timeout(WAIT)
        .expect("valid request reached adapter");
    assert!(waiters.lock().unwrap().contains_key("no-adapter-response"));

    let finished_by_deadline = handler_done_rx.recv_timeout(Duration::from_millis(350));
    let waiter_removed_by_deadline = !waiters.lock().unwrap().contains_key("no-adapter-response");
    let slot_released_by_deadline = clients.load(Ordering::Acquire) == 0;
    release_peer_tx.send(()).unwrap();
    adapter_peer.join().unwrap();
    handler.join().unwrap();
    assert!(
        finished_by_deadline.is_ok(),
        "relay handler kept its waiter and client slot past the accept deadline"
    );
    assert!(waiter_removed_by_deadline, "waiter remained after deadline");
    assert!(
        slot_released_by_deadline,
        "client permit remained after deadline"
    );
    let later_client = McpRelayClientPermit::try_acquire(clients).unwrap();
    drop(later_client);
}

#[test]
fn a_slow_client_beyond_the_admission_limit_is_closed_without_waiting_for_a_line() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("mcp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused-cp.sock"));
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    serve_mcp_relay(listener, link, waiters);

    // Every connection stays open without sending a byte. The client cap must
    // apply before a handler thread starts reading.
    let mut clients = Vec::new();
    for _ in 0..32 {
        clients.push(UnixStream::connect(&socket_path).unwrap());
    }
    let mut excess = UnixStream::connect(&socket_path).unwrap();
    excess.set_read_timeout(Some(WAIT)).unwrap();
    let mut byte = [0u8; 1];
    let result = std::io::Read::read(&mut excess, &mut byte);
    assert_eq!(result.unwrap(), 0, "the over-limit slow client stayed open");
    drop(clients);
}

#[test]
fn a_dripping_client_releases_its_slot_at_the_absolute_accept_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused-cp.sock"));
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    let clients = Arc::new(AtomicUsize::new(0));
    let permit = McpRelayClientPermit::try_acquire(Arc::clone(&clients)).unwrap();
    let (mut peer, server) = UnixStream::pair().unwrap();
    // A shortened relay accept deadline, passed to the code under test. The
    // test does not wait on it.
    let started = Instant::now();
    let deadline = started + Duration::from_millis(180);
    let relay = thread::spawn(move || {
        serve_mcp_client_admitted_until(server, link, waiters, permit, deadline)
    });
    let dripper = thread::spawn(move || {
        // About 650 ms of bytes in total, well past the 180 ms deadline.
        for _ in 0..18 {
            if peer.write_all(b"x").is_err() {
                return;
            }
            window(Duration::from_millis(35), "the gap between dripped bytes");
        }
        let _ = peer.shutdown(std::net::Shutdown::Write);
    });

    relay.join().unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(150),
        "expired too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(400),
        "drip extended the deadline: {elapsed:?}"
    );
    dripper.join().unwrap();

    assert_eq!(clients.load(Ordering::Acquire), 0);
    let later_client = McpRelayClientPermit::try_acquire(clients).unwrap();
    drop(later_client);
}

#[test]
fn an_overlong_private_relay_request_is_closed_without_entering_the_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused-cp.sock"));
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    let (mut client, server) = UnixStream::pair().unwrap();
    let relay = thread::spawn(move || serve_mcp_client(server, link, waiters));

    // The relay closes as soon as it has read past the limit, without waiting
    // for the newline. When it gets there before the newline is written, the
    // write meets the closed socket, and that refusal is the same close the
    // read below looks for.
    let written = client
        .write_all(&vec![b'x'; mcp::MCP_RELAY_MAX_REQUEST_BYTES + 1])
        .and_then(|()| client.write_all(b"\n"));
    let closed = match written {
        Err(error) if is_closed_by_peer(&error) => true,
        Err(error) => panic!("writing the overlong request failed: {error}"),
        Ok(()) => {
            client.set_read_timeout(Some(WAIT)).unwrap();
            let mut byte = [0u8; 1];
            match std::io::Read::read(&mut client, &mut byte) {
                Ok(count) => count == 0,
                Err(error) => is_closed_by_peer(&error),
            }
        }
    };
    assert!(closed, "overlong request connection remained open");
    relay.join().unwrap();
}

fn is_closed_by_peer(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

#[test]
fn a_truncated_private_relay_request_is_not_parsed_or_forwarded() {
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused-cp.sock"));
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    let (mut client, server) = UnixStream::pair().unwrap();
    let relay = thread::spawn(move || serve_mcp_client(server, link.clone(), waiters));
    let request = mcp::RelayRequest {
        request_id: "truncated".into(),
        request: McpRequest::ListResidents,
    };
    serde_json::to_writer(&mut client, &request).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(std::io::Read::read(&mut client, &mut byte).unwrap(), 0);
    relay.join().unwrap();
}

#[test]
fn the_existing_outstanding_operation_limit_refuses_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let args = args_for_link(dir.path(), &dir.path().join("unused-cp.sock"));
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    let waiters = Arc::clone(&link.lock().unwrap().mcp_waiters);
    for index in 0..MAX_MCP_RELAY_WAITERS {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let identity = Arc::new(());
        waiters
            .lock()
            .unwrap()
            .insert(format!("operation-{index}"), McpWaiter { identity, sender });
    }
    let (mut client, server) = UnixStream::pair().unwrap();
    let server_waiters = Arc::clone(&waiters);
    let relay = thread::spawn(move || serve_mcp_client(server, link, server_waiters));
    let request = mcp::RelayRequest {
        request_id: "operation-over-limit".into(),
        request: McpRequest::ListResidents,
    };
    serde_json::to_writer(&mut client, &request).unwrap();
    client.write_all(b"\n").unwrap();
    let mut reader = BufReader::new(client);
    let mut response_line = String::new();
    reader.read_line(&mut response_line).unwrap();
    let reply: RelayReply = serde_json::from_str(&response_line).unwrap();
    assert_eq!(reply.request_id, "operation-over-limit");
    assert!(matches!(reply.response, McpResponse::Unsupported { .. }));
    assert_eq!(waiters.lock().unwrap().len(), MAX_MCP_RELAY_WAITERS);
    relay.join().unwrap();
}

#[test]
fn concurrent_refusal_and_trace_writes_remain_complete_adapter_lines() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind adapter");
    let args = args_for_link(dir.path(), &socket);
    let mut link = Link::new(&args, Some(Arc::new(RefusingSink)));
    let (hello_tx, hello_rx) = mpsc::sync_channel(1);
    let (send_inbound_tx, send_inbound_rx) = mpsc::sync_channel(1);
    let peer = thread::spawn(move || {
        let stream = accept(&listener, "the shim to dial");
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        reader.read_line(&mut hello).unwrap();
        assert!(matches!(
            serde_json::from_str::<ShimToCp>(&hello).unwrap(),
            ShimToCp::Hello { .. }
        ));
        drop(reader);

        hello_tx.send(()).unwrap();
        send_inbound_rx.recv().unwrap();
        let mut writer = stream;
        writeln!(
            writer,
            "{}",
            serde_json::to_string(&CpToShim::ResidentMessage {
                message_id: "message-1".into(),
                request_id: "request-1".into(),
                text: "refuse this".into(),
            })
            .unwrap()
        )
        .unwrap();
        // The 8 MiB shim write fills the small send buffer before the test
        // reads it, so the refusal write must contend with a normal write
        // already in progress.
        window(
            Duration::from_millis(50),
            "the 8 MiB write fills the buffer",
        );

        let mut reader = BufReader::new(writer);
        let mut lines = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(!line.is_empty(), "shim closed before both lines arrived");
            lines.push(
                serde_json::from_str::<ShimToCp>(&line).unwrap_or_else(|err| {
                    panic!("adapter output was interleaved: {err}: {line:?}")
                }),
            );
        }
        lines
    });

    link.connect().unwrap();
    hello_rx.recv_timeout(WAIT).unwrap();
    let send_buffer: libc::c_int = 1024;
    let option = unsafe {
        libc::setsockopt(
            link.sock.as_ref().unwrap().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &send_buffer as *const _ as *const libc::c_void,
            std::mem::size_of_val(&send_buffer) as libc::socklen_t,
        )
    };
    assert_eq!(option, 0, "set a small socket send buffer");
    let (send_done_tx, send_done_rx) = mpsc::sync_channel(1);
    let sender = thread::spawn(move || {
        let huge_record = serde_json::json!({
            "type": "system",
            "subtype": "concurrent-write-test",
            "payload": "x".repeat(8 * 1024 * 1024),
        });
        link.send(&ShimToCp::Trace {
            model_id: "tunel-abcd".into(),
            record: huge_record,
        });
        send_done_tx.send(()).unwrap();
    });
    window(Duration::from_millis(50), "the 8 MiB write is under way");
    send_inbound_tx.send(()).unwrap();
    send_done_rx.recv_timeout(WAIT).unwrap();
    sender.join().unwrap();

    let lines = peer.join().unwrap();
    assert!(
        lines
            .iter()
            .any(|line| matches!(line, ShimToCp::Trace { .. })),
        "normal shim trace line was lost: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| matches!(
            line,
            ShimToCp::ResidentMessageOutcome {
                message_id,
                request_id,
                ..
            } if message_id == "message-1" && request_id == "request-1"
        )),
        "refusal outcome line was lost: {lines:?}"
    );
}

#[test]
fn successful_sink_delivery_does_not_claim_a_harness_outcome() {
    let (mut cp, shim) = UnixStream::pair().unwrap();
    let (sink_tx, sink_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        read_control_plane(
            shim,
            Arc::new(ChannelSink(sink_tx)),
            "resident-1".into(),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(())),
            OutcomeReceipts::default().reader(),
        );
    });

    writeln!(
        cp,
        "{}",
        serde_json::to_string(&CpToShim::ResidentMessage {
            message_id: "message-1".into(),
            request_id: "request-1".into(),
            text: "from coordinator".into(),
        })
        .unwrap()
    )
    .unwrap();
    assert!(matches!(
        sink_rx.recv_timeout(WAIT).unwrap(),
        CpToShim::ResidentMessage { message_id, .. } if message_id == "message-1"
    ));

    cp.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut line = String::new();
    let error = BufReader::new(cp.try_clone().unwrap())
        .read_line(&mut line)
        .expect_err("sink delivery is transport acceptance, not harness acceptance");
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "successful sink delivery produced an adapter outcome: {line:?} ({error})"
    );

    drop(cp);
    reader.join().unwrap();
}

#[test]
fn immediate_adapter_failure_returns_a_correlated_refusal() {
    let (mut cp, shim) = UnixStream::pair().unwrap();
    let reader = thread::spawn(move || {
        read_control_plane(
            shim,
            Arc::new(RefusingSink),
            "resident-1".into(),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(())),
            OutcomeReceipts::default().reader(),
        );
    });

    writeln!(
        cp,
        "{}",
        serde_json::to_string(&CpToShim::ResidentMessage {
            message_id: "message-refused-1".into(),
            request_id: "message-refused-1".into(),
            text: "from coordinator".into(),
        })
        .unwrap()
    )
    .unwrap();
    let lines = lines_from(cp, 1);
    let [ShimToCp::ResidentMessageOutcome {
        message_id,
        request_id,
        outcome: ResidentMessageOutcome::Refused { detail },
        ..
    }] = lines.as_slice()
    else {
        panic!("adapter failure did not return one correlated refusal");
    };
    assert_eq!(message_id, "message-refused-1");
    assert_eq!(request_id, "message-refused-1");
    assert!(detail.contains("fixture refuses resident messages"));
    reader.join().unwrap();
}

#[test]
fn adapter_line_writer_serializes_a_slow_partial_write_with_the_next_line() {
    #[derive(Default)]
    struct SharedState {
        bytes: Vec<u8>,
        first_partial: bool,
        release_first: bool,
    }

    struct GatedWriter {
        state: Arc<(Mutex<SharedState>, std::sync::Condvar)>,
        first: bool,
        partial_tx: Option<mpsc::SyncSender<()>>,
        second_write_tx: Option<mpsc::SyncSender<()>>,
    }

    impl std::io::Write for GatedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let (state, ready) = &*self.state;
            let mut state = state.lock().unwrap();
            if self.first && !state.first_partial {
                let partial = bytes.len().min(2);
                state.bytes.extend_from_slice(&bytes[..partial]);
                state.first_partial = true;
                self.partial_tx.take().unwrap().send(()).unwrap();
                ready.notify_all();
                while !state.release_first {
                    state = ready.wait(state).unwrap();
                }
                return Ok(partial);
            }
            state.bytes.extend_from_slice(bytes);
            if let Some(written) = self.second_write_tx.take() {
                written.send(()).unwrap();
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let write_lock = Arc::new(Mutex::new(()));
    let state = Arc::new((
        Mutex::new(SharedState::default()),
        std::sync::Condvar::new(),
    ));
    let (partial_tx, partial_rx) = mpsc::sync_channel(1);
    let (second_attempt_tx, second_attempt_rx) = mpsc::sync_channel(1);
    let (second_write_tx, second_write_rx) = mpsc::sync_channel(1);

    let first_lock = Arc::clone(&write_lock);
    let first_state = Arc::clone(&state);
    let first = thread::spawn(move || {
        let mut writer = GatedWriter {
            state: first_state,
            first: true,
            partial_tx: Some(partial_tx),
            second_write_tx: None,
        };
        write_adapter_line(&first_lock, &mut writer, r#"{"first":true}"#).unwrap();
    });
    partial_rx.recv_timeout(WAIT).unwrap();

    let second_lock = Arc::clone(&write_lock);
    let second_state = Arc::clone(&state);
    let second = thread::spawn(move || {
        let mut writer = GatedWriter {
            state: second_state,
            first: false,
            partial_tx: None,
            second_write_tx: Some(second_write_tx),
        };
        second_attempt_tx.send(()).unwrap();
        write_adapter_line(&second_lock, &mut writer, r#"{"second":true}"#).unwrap();
    });
    second_attempt_rx.recv_timeout(WAIT).unwrap();
    assert!(
        second_write_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err(),
        "the second adapter line wrote while the first line was partial"
    );

    let (guard, released) = &*state;
    let mut guard = guard.lock().unwrap();
    guard.release_first = true;
    released.notify_all();
    drop(guard);
    first.join().unwrap();
    second.join().unwrap();

    let bytes = state.0.lock().unwrap().bytes.clone();
    let lines = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            serde_json::json!({"first": true}),
            serde_json::json!({"second": true})
        ]
    );
}

fn a_reported_model(model_id: &str) -> ShimToCp {
    ShimToCp::HarnessModelState {
        model_id: model_id.into(),
        harness_model: Some("claude-opus-5".into()),
        available: vec!["opus".into(), "sonnet".into()],
        entries: vec![
            proto::payload::HarnessModelEntry {
                id: "opus".into(),
                label: "Opus 5.5".into(),
                resolved: Some("claude-opus-5-5".into()),
            },
            proto::payload::HarnessModelEntry {
                id: "sonnet".into(),
                label: "Sonnet 5.5".into(),
                resolved: Some("claude-sonnet-5-5".into()),
            },
        ],
    }
}

/// The control plane holds each resident's model in memory only, so every
/// restart of it (every deploy) clears the model from every row until the
/// resident sends it again. The shim resends it on reconnect, and the test is
/// here because no harness module is notified of a reconnect.
///
/// Mutation: delete the `replay_harness_model_state()` call at the end of
/// `drain`, or the line in `connect` that sets `replay_state_pending`. Run by
/// hand, the second connection then carries only the `Hello` and the trace,
/// and the `assert_eq!` on the resent state fails on the trace.
#[test]
fn a_reconnect_re_states_the_model_the_control_plane_forgot() {
    let dir = std::env::temp_dir().join(format!("tunel-replay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let socket = dir.join("cp.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let args = Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        socket.to_str().expect("socket path"),
        "--dir",
        "/nonexistent",
        "--spool",
        dir.join("spool").to_str().expect("spool path"),
    ]);
    let mut link = Link::new(&args, None);

    link.send(&a_reported_model("tunel-abcd"));
    let first = accept(&listener, "the first connection");
    let opening = lines_from(first.try_clone().unwrap(), 2);
    assert!(matches!(opening[0], ShimToCp::Hello { .. }), "{opening:?}");
    assert_eq!(opening[1], a_reported_model("tunel-abcd"));

    // The control plane closes the connection and restarts, as in a deploy.
    // The socket is shut down rather than only dropped: a process forked
    // elsewhere in this test binary can hold a copy of the descriptor
    // briefly, and after a drop alone the peer still appears connected, so
    // no redial happens.
    first.shutdown(std::net::Shutdown::Both).unwrap();
    // Resets the redial interval so the test does not wait it out.
    link.next_attempt = Instant::now();
    link.send(&ShimToCp::Trace {
        model_id: "tunel-abcd".into(),
        record: serde_json::json!({"type":"user"}),
    });

    let second = accept(&listener, "the redial");
    let reopened = lines_from(second, 3);
    assert!(
        matches!(reopened[0], ShimToCp::Hello { .. }),
        "a reconnect did not re-announce the resident: {reopened:?}"
    );
    assert_eq!(
        reopened[1],
        a_reported_model("tunel-abcd"),
        "the model was not re-stated after the reconnect: {reopened:?}"
    );
    // The state arrives before the record that caused the redial.
    assert!(
        matches!(reopened[2], ShimToCp::Trace { .. }),
        "{reopened:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shim that never received a model state sends none on reconnect, neither
/// an invented one nor a wait for one.
///
/// Mutation: make `replay_harness_model_state` write a `HarnessModelState`
/// with `harness_model: None` when it holds nothing. Run by hand, the
/// reconnect then carries three messages, the second is not the trace, and the
/// `assert_eq!` below fails.
#[test]
fn a_reconnect_says_nothing_about_a_model_nobody_reported() {
    let dir = std::env::temp_dir().join(format!("tunel-noreplay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let socket = dir.join("cp.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let args = Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        socket.to_str().expect("socket path"),
        "--dir",
        "/nonexistent",
        "--spool",
        dir.join("spool").to_str().expect("spool path"),
    ]);
    let mut link = Link::new(&args, None);
    let trace = ShimToCp::Trace {
        model_id: "tunel-abcd".into(),
        record: serde_json::json!({"type":"user"}),
    };
    link.send(&trace);
    let first = accept(&listener, "the first connection");
    lines_from(first.try_clone().unwrap(), 2);
    // Shut down, not only dropped, for the reason given in the test above.
    first.shutdown(std::net::Shutdown::Both).unwrap();

    link.next_attempt = Instant::now();
    link.send(&trace);
    let second = accept(&listener, "the redial");
    let reopened = lines_from(second, 2);
    assert!(
        matches!(reopened[0], ShimToCp::Hello { .. }),
        "{reopened:?}"
    );
    assert_eq!(
        reopened[1], trace,
        "a resident that reported no model still said something about one: {reopened:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The chosen model passes from argv into the harness start arguments, under
/// the flag the control plane writes. The flag is `--harness-model`, never
/// `--model`, because `--model-id` on the same command line names the
/// resident.
///
/// Mutation: drop `harness_model: args.harness_model.clone()` from
/// `start_args_for`. Run by hand, the second assertion then reads `None` and
/// fails while the first, which checks only what clap parsed, passes. That is
/// why there are two.
#[test]
fn the_chosen_model_reaches_the_harness_from_argv() {
    let args = Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        "/nonexistent/cp.sock",
        "--dir",
        "/nonexistent",
        "--harness-model",
        "sonnet",
    ]);
    assert_eq!(args.harness_model.as_deref(), Some("sonnet"));
    // The parsed argv proves only that clap read the flag. This checks the
    // value the harness module receives.
    let start = start_args_for(&args, None, false, false).unwrap();
    assert_eq!(start.harness_model.as_deref(), Some("sonnet"));
    assert_eq!(
        start.model_id, "tunel-abcd",
        "the resident's own id came across as the model to run"
    );
}

/// A launch that names no model must stay distinguishable from one that does.
/// An absent model means the harness's own configuration decides, which the
/// operator set outside this process.
#[test]
fn a_shim_told_no_model_does_not_invent_one() {
    let args = Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        "/nonexistent/cp.sock",
        "--dir",
        "/nonexistent",
    ]);
    assert_eq!(args.harness_model, None);
    assert_eq!(
        start_args_for(&args, None, false, false)
            .unwrap()
            .harness_model,
        None
    );
}

/// The provider passes from argv, where the launcher writes it, into the
/// harness start arguments, and an absent provider stays absent.
///
/// Mutation: drop the provider from `start_args_for`, and the first assertion
/// reads `None`.
#[test]
fn the_provider_reaches_the_harness_from_argv() {
    let base = [
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        "/nonexistent/cp.sock",
        "--dir",
        "/nonexistent",
        "--harness",
        "codex",
    ];
    let with = Args::parse_from(base.iter().copied().chain([
        "--provider",
        "ollama",
        "--harness-model",
        "qwen3:0.6b",
    ]));
    let start = start_args_for(&with, None, false, false).expect("a known provider");
    assert_eq!(start.provider, Some(proto::harness::Provider::Ollama));
    assert_eq!(start.harness_model.as_deref(), Some("qwen3:0.6b"));
    let without = Args::parse_from(base);
    assert_eq!(
        start_args_for(&without, None, false, false)
            .expect("no provider")
            .provider,
        None
    );
}

/// An unrecognised provider word stops the start with an error naming the
/// word. Running the harness on its default provider instead would spend on
/// an account the operator did not choose.
#[test]
fn an_unknown_provider_stops_the_start() {
    let args = Args::parse_from([
        "tunel-resident",
        "--model-id",
        "tunel-abcd",
        "--socket",
        "/nonexistent/cp.sock",
        "--dir",
        "/nonexistent",
        "--provider",
        "openrouter",
    ]);
    let err = start_args_for(&args, None, false, false)
        .err()
        .expect("an unknown provider was accepted");
    assert!(err.to_string().contains("\"openrouter\""), "{err}");
}

#[test]
fn a_shim_launched_as_codex_becomes_a_codex_session() {
    // A match arm can be present and correct yet unreachable, so the test
    // runs the dispatch. Only a Codex session opens a thread, and only the
    // app-server handshake produces this id, so a shim that ran Claude
    // instead cannot produce this message.
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake-codex-app-server.sh"
    );
    let mut started = match start_harness(Harness::Codex, &start_args(bin)) {
        Ok(started) => started,
        Err(failure) => panic!(
            "a codex resident did not start: {:#} ({:?})",
            failure.error, failure.records
        ),
    };
    // The read is bounded because the fixture, like the real server, stays
    // alive waiting for a turn, so the stream never closes.
    let announced = std::iter::from_fn(|| started.source.next_message())
        .take(5)
        .find(|msg| matches!(msg, ShimToCp::SessionStarted { .. }))
        .expect("a codex resident announces its thread");
    assert_eq!(
        announced,
        ShimToCp::SessionStarted {
            model_id: "tunel-abcd".into(),
            session_id: "t-fake-thread".into(),
            authority_generation: None,
            authority_revision: None,
            resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unknown),
        }
    );
}

#[test]
fn a_codex_resident_can_put_a_question_to_the_operator() {
    // No other test catches a missing approvals handler. Without one, the
    // session refuses every server request with a JSON-RPC error: the
    // resident runs, traces and accepts messages, but its shim answers every
    // question "no" and no card reaches the phone.
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake-codex-app-server.sh"
    );
    let started = match start_harness(Harness::Codex, &start_args(bin)) {
        Ok(started) => started,
        Err(failure) => panic!("a codex resident did not start: {:#}", failure.error),
    };
    // The source is read on a thread and awaited with a deadline. In the
    // failure this test catches, no approval request is ever sent, and an
    // inline read would hang instead of failing.
    let harness::Started { sink, mut source } = started;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Some(msg) = source.next_message() {
            if tx.send(msg).is_err() {
                return;
            }
        }
    });
    let mut seen: Vec<ShimToCp> = Vec::new();
    let asked = wait_past(PROCESS_START, "the operator to be asked", || {
        match rx.try_recv() {
            Ok(ShimToCp::ApprovalRequested { request, .. }) => Ok(Some(request)),
            Ok(msg) => {
                seen.push(msg);
                Ok(None)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(format!("the session ended without asking: {seen:?}"))
            }
        }
    });
    // The request id is the server's id prefixed with this process's epoch.
    // Codex numbers its requests from 0 in every process, so an unprefixed id
    // would collide with one already resolved in the trace after a pick-up.
    // The epoch is generated per process, so the test checks only the suffix.
    assert!(
        asked.request_id.ends_with(".100"),
        "the card does not name the server's question: {}",
        asked.request_id
    );
    assert_ne!(asked.request_id, "100", "the id is not stamped at all");
    assert!(
        !format!("{seen:?}").contains("unknown_server_request"),
        "the shim refused a question it is meant to carry: {seen:?}"
    );
    sink.deliver(&CpToShim::ApprovalDecided {
        request_id: asked.request_id.clone(),
        decision: tunel_cp::approval::Decision::Allow { suggestion: None },
        input: asked.input.clone(),
    })
    .expect("the operator's answer reached the harness");
}

#[test]
fn a_codex_resident_with_a_tool_allowlist_records_no_note_about_it() {
    // The allowlist is a Claude flag. A Codex session must not write a record
    // saying it was not applied, because the phone would show a line about
    // the backend that the operator cannot act on.
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake-codex-app-server.sh"
    );
    let mut args = start_args(bin);
    args.allowed_tools = Some("Read,Grep".into());
    let started = match start_harness(Harness::Codex, &args) {
        Ok(started) => started,
        Err(failure) => panic!("a codex resident did not start: {:#}", failure.error),
    };
    let harness::Started {
        sink: _sink,
        mut source,
    } = started;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Some(msg) = source.next_message() {
            if tx.send(msg).is_err() {
                return;
            }
        }
    });
    // Reads until no message arrives within the wait bound, because the
    // fixture stays alive waiting for a turn and the stream never ends.
    let seen: Vec<ShimToCp> = std::iter::from_fn(|| rx.recv_timeout(WAIT).ok())
        .take(1000)
        .collect();
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, ShimToCp::SessionStarted { .. })),
        "the session never started, so nothing here was read: {seen:?}"
    );
    assert!(
        !format!("{seen:?}").contains("allowed_tools_not_applied"),
        "the shim still records a note about the allowlist: {seen:?}"
    );
}

#[test]
fn a_shim_launched_as_claude_is_still_a_claude_shim() {
    // The argv `--print --output-format stream-json` is
    // Claude's argv only, and given it the fixture exits instead of running
    // the Codex protocol.
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake-codex-app-server.sh"
    );
    let mut started = match start_harness(Harness::ClaudeCode, &start_args(bin)) {
        Ok(started) => started,
        Err(failure) => panic!("claude's arm did not run: {:#}", failure.error),
    };
    // The initial context poll can fail on the closed stdin, so that one
    // adapter notice is allowed. Any protocol or session event fails the test.
    let first = started.source.next_message();
    match first {
        None => {}
        Some(ShimToCp::Trace { model_id, record }) => {
            assert_eq!(model_id, "tunel-abcd");
            assert_eq!(
                record,
                serde_json::json!({
                    "type": "tunel",
                    "subtype": "harness_input_unavailable",
                    "detail": "The resident stopped because its harness stopped accepting input.",
                }),
                "the claude arm returned an unexpected trace"
            );
            let after_notice = started.source.next_message();
            assert!(
                after_notice.is_none(),
                "expected EOF after the input-failure notice, got {after_notice:?}"
            );
        }
        other => panic!("the claude arm spoke the codex protocol: {other:?}"),
    }
}

#[test]
fn a_harness_word_this_build_cannot_become_is_refused_rather_than_defaulted() {
    // A launch starts a process with write authority over a directory.
    // Defaulting an unknown word to the first harness would make a resident
    // write its session into the other harness's state with no error.
    let err = harness_named("gpt-5-cli").expect_err("an unknown harness is refused");
    let said = format!("{err:#}");
    assert!(said.contains("gpt-5-cli"), "{said}");
    assert!(
        said.contains("claude-code") && said.contains("codex"),
        "{said}"
    );
}

#[test]
fn the_two_words_this_build_answers_to_are_the_ones_on_the_wire() {
    // The launcher passes the wire word through unchanged, so renaming it on
    // one side only produces a resident that will not start.
    assert_eq!(
        harness_named("claude-code").expect("claude"),
        Harness::ClaudeCode
    );
    assert_eq!(harness_named("codex").expect("codex"), Harness::Codex);
}

use proto::dictation::*;
use proto::link::CpToTun;
use proto::testing::{wait, WAIT};
use std::collections::BTreeMap;
use std::io::Read;
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tunel_cp::daemon::{frame, Cp};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{self, CollectedLink, CpBuilder, Vocabulary};

struct Rig {
    cp: Arc<Cp>,
    cfg: tunel_cp::daemon::CpConfig,
    relay: UnixStream,
    listener: UnixListener,
    asr: UnixListener,
    link: CollectedLink,
    runner: Option<std::thread::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

fn accept(listener: &UnixListener) -> UnixStream {
    listener.set_nonblocking(true).unwrap();
    let stream = wait("a dedicated socket connection", || {
        match listener.accept() {
            Ok((stream, _)) => Ok(Some(stream)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    });
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    stream
}

impl Rig {
    fn new() -> Self {
        std::fs::create_dir_all("../../tmp/t").unwrap();
        let dir = tempfile::Builder::new()
            .prefix("dict-")
            .tempdir_in("../../tmp/t")
            .unwrap();
        let base = dir
            .path()
            .strip_prefix(std::env::current_dir().unwrap())
            .unwrap();
        let builder = CpBuilder::new(base);
        let cfg = builder.config();
        let cp = builder.open();
        testing::register_resident_at(&cfg.registry_path, "resident", ResidentState::Running);
        testing::register_resident_at(&cfg.registry_path, "other", ResidentState::Stopped);
        let listener =
            UnixListener::bind(dictation_ingress_socket_beside(&cfg.tunnel_socket)).unwrap();
        let asr = UnixListener::bind(asr_socket_under(&cfg.store_dir)).unwrap();
        let link = testing::collect(cp.clone(), UnixListener::bind(&cfg.tunnel_socket).unwrap());
        let runner_cp = cp.clone();
        let runner = std::thread::spawn(move || testing::run_dictation(&runner_cp));
        let relay = accept(&listener);
        Self {
            cp,
            cfg,
            relay,
            listener,
            asr,
            link,
            runner: Some(runner),
            _dir: dir,
        }
    }

    fn send(&mut self, header: DictationIngress, body: &[u8]) {
        write_packet(&mut self.relay, &header, body).unwrap();
    }

    fn begin(&mut self, ingress: &str, device: &str, nonce: &str) -> UnixStream {
        self.send(start(ingress, device, nonce), &[]);
        let mut service = accept(&self.asr);
        let (command, body): (AsrCommand, _) = packet(&mut service);
        let AsrCommand::Start {
            ingress_id,
            audio_format,
            language,
            left_context,
            right_context,
            vocabulary,
        } = command
        else {
            panic!("expected ASR Start")
        };
        assert_eq!(ingress_id, ingress);
        assert_eq!(audio_format, DictationAudioFormat::PcmS16le16khzMono);
        assert_eq!(language, DictationLanguage::En);
        assert_eq!(left_context, "Arc<Cp>");
        assert_eq!(right_context, "stop_ack");
        assert!(vocabulary.len() <= DICTATION_VOCABULARY_MAX_TERMS);
        assert!(body.is_empty());
        service
    }

    fn terminal(&mut self, id: &str) {
        assert_eq!(
            packet::<DictationEgress>(&mut self.relay),
            (
                DictationEgress::Terminal {
                    ingress_id: id.into()
                },
                vec![]
            )
        );
    }

    fn failure(&self, id: &str, stage: &str, reason: &str) {
        let results = wait("a direct dictation failure", || {
            let results = self.link.sent();
            Ok(results.iter().any(|m| matches!(m, CpToTun::Direct { frame, .. } if frame.kind == DICTATION_FAILED && frame.body.as_ref().unwrap()["request_id"] == id)).then_some(results))
        });
        let frame = results
            .iter()
            .find_map(|m| match m {
                CpToTun::Direct { frame, .. }
                    if frame.kind == DICTATION_FAILED
                        && frame.body.as_ref().unwrap()["request_id"] == id =>
                {
                    Some(frame)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(frame.seq, 0);
        assert_eq!(frame.body.as_ref().unwrap()["stage"], stage);
        assert_eq!(frame.body.as_ref().unwrap()["reason"], reason);
    }

    fn wait_for_direct(&self, kind: &str, request_id: &str) {
        wait("a direct dictation result", || {
            Ok(self
                .link
                .sent()
                .iter()
                .any(|m| matches!(m, CpToTun::Direct { frame, .. } if frame.kind == kind && frame.body.as_ref().unwrap()["request_id"] == request_id))
                .then_some(()))
        });
    }

    fn reusable(&mut self) {
        let mut next = self.begin("next", "phone", &format!("next-{}", proto::frame::now_ms()));
        self.send(
            DictationIngress::Cancel {
                ingress_id: "next".into(),
            },
            &[],
        );
        self.terminal("next");
        eof(&mut next);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        testing::shutdown(&self.cp);
        self.relay.shutdown(Shutdown::Both).ok();
        if let Some(runner) = self.runner.take() {
            runner.join().unwrap();
        }
        self.link.close();
    }
}

fn packet<H: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> (H, Vec<u8>) {
    read_packet(stream, DICTATION_MAX_HEADER_BYTES, DICTATION_MAX_BODY_BYTES).unwrap()
}

fn start(id: &str, device: &str, nonce: &str) -> DictationIngress {
    let payload = serde_json::json!({ "action": "dictate_begin", "model_id": "resident", "request_id": "same", "left_context": "Arc<Cp>", "right_context": "stop_ack", "nonce": nonce, "issued_at": proto::frame::now_ms() });
    DictationIngress::Start {
        ingress_id: id.into(),
        device_id: device.into(),
        request_id: "same".into(),
        frame: Box::new(frame(
            "control",
            Some("UNTRUSTED"),
            "dictate_begin",
            serde_json::json!({ "payload": payload.to_string(), "sig": "already verified by tunneld" }),
        )),
    }
}

fn eof(stream: &mut UnixStream) {
    // The optional Cancel notification may arrive first. Only EOF proves CP closed every
    // descriptor before Terminal.
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
}

fn channel_files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            (p.extension().is_some_and(|e| e == "jsonl"))
                .then(|| (p.clone(), std::fs::read(p).unwrap()))
        })
        .collect()
}

fn begin_vocabulary(rig: &mut Rig, id: &str) -> (UnixStream, Vec<String>) {
    rig.send(start(id, "phone", id), &[]);
    let mut service = accept(&rig.asr);
    let (command, body): (AsrCommand, _) = packet(&mut service);
    let AsrCommand::Start {
        ingress_id,
        vocabulary,
        ..
    } = command
    else {
        panic!("expected ASR Start with vocabulary");
    };
    assert_eq!(ingress_id, id);
    assert!(body.is_empty());
    (service, vocabulary)
}

fn cancel(rig: &mut Rig, id: &str, service: &mut UnixStream) {
    rig.send(
        DictationIngress::Cancel {
            ingress_id: id.into(),
        },
        &[],
    );
    rig.terminal(id);
    eof(service);
}

fn exact_registry_failure(rig: &mut Rig, id: &str, reason: &str) {
    rig.terminal(id);
    rig.failure("same", "admission", reason);
    let failures: Vec<_> = rig
        .link
        .sent()
        .into_iter()
        .filter_map(|message| match message {
            CpToTun::Direct { device_id, frame } if frame.kind == DICTATION_FAILED => {
                Some((device_id, frame))
            }
            _ => None,
        })
        .collect();
    assert_eq!(failures.len(), 1);
    let (device, frame) = &failures[0];
    assert_eq!(device, "phone");
    assert_eq!(frame.model_id.as_deref(), Some("resident"));
    assert_eq!(
        frame.body.as_ref().unwrap(),
        &serde_json::json!({
            "model_id": "resident", "request_id": "same", "stage": "admission", "reason": reason,
        })
    );
    rig.asr.set_nonblocking(true).unwrap();
    assert_eq!(
        rig.asr.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn bare_registry_lock_reads_legacy_vocabulary_without_writing_and_matches_locked_loader() {
    let mut rig = Rig::new();
    let held = proto::lockfile::exclusive(
        &proto::lockfile::sibling(&rig.cfg.registry_path, ".lock"),
        true,
    )
    .unwrap();
    let mut raw: BTreeMap<String, ResidentRecord> =
        serde_json::from_slice(&std::fs::read(&rig.cfg.registry_path).unwrap()).unwrap();
    let directory = rig.cfg.store_dir.join("legacy-workspace");
    std::fs::create_dir(&directory).unwrap();
    for row in raw.values_mut() {
        row.name = "Legacy Polyglot".into();
        row.dir = directory.clone();
    }
    assert_eq!(
        raw.keys().map(String::as_str).collect::<Vec<_>>(),
        ["other", "resident"]
    );
    assert_eq!(
        raw.values()
            .filter(|row| row.name == "Legacy Polyglot")
            .count(),
        2
    );
    let expected_name = "Legacy Polyglot · dent";
    let operator = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".config/tunel/dictation-vocabulary.txt");
    let raw_record = &raw["resident"];
    assert!(
        !Vocabulary::for_request(raw_record, &operator, "Arc<Cp>", "stop_ack")
            .0
            .iter()
            .any(|term| term == expected_name),
        "legacy suffix must not come from any raw vocabulary source"
    );
    let mut expected_record = raw_record.clone();
    expected_record.name = expected_name.into();
    expected_record.dir = std::fs::canonicalize(&directory).unwrap();
    let expected = Vocabulary::for_request(&expected_record, &operator, "Arc<Cp>", "stop_ack").0;
    let bytes = serde_json::to_string_pretty(&raw).unwrap();
    proto::lockfile::write_replacing(&rig.cfg.registry_path, &bytes).unwrap();
    let (mut service, actual) = begin_vocabulary(&mut rig, "legacy-held");
    assert_eq!(
        actual, expected,
        "whole-map migration must contribute the duplicate-name suffix"
    );
    assert_eq!(
        std::fs::read(&rig.cfg.registry_path).unwrap(),
        bytes.as_bytes(),
        "committed read must leave legacy bytes untouched"
    );
    cancel(&mut rig, "legacy-held", &mut service);
    drop(held);
    let reference = Registry::load_or_create(&rig.cfg.registry_path).unwrap();
    assert_eq!(
        actual,
        Vocabulary::for_request(
            reference.get("resident").unwrap(),
            &operator,
            "Arc<Cp>",
            "stop_ack"
        )
        .0
    );
}

#[test]
fn next_dictation_press_observes_published_name_and_directory_with_writer_held() {
    let mut rig = Rig::new();
    let mut writer = Registry::load_or_create(&rig.cfg.registry_path).unwrap();
    let mut record = writer.get("resident").unwrap().clone();
    record.name = "Old dictation name".into();
    record.dir = rig.cfg.store_dir.join("old-vocabulary-directory");
    std::fs::create_dir(&record.dir).unwrap();
    writer.insert(record.clone()).unwrap();
    drop(writer);
    let (mut first, old) = begin_vocabulary(&mut rig, "old-metadata");
    assert!(old.iter().any(|term| term == "Old dictation name"));
    assert!(old.iter().any(|term| term == "old-vocabulary-directory"));
    cancel(&mut rig, "old-metadata", &mut first);
    let mut writer = Registry::load_or_create(&rig.cfg.registry_path).unwrap();
    record.name = "New dictation name".into();
    record.dir = rig.cfg.store_dir.join("new-vocabulary-directory");
    std::fs::create_dir(&record.dir).unwrap();
    writer.insert(record.clone()).unwrap();
    let operator = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".config/tunel/dictation-vocabulary.txt");
    record.dir = std::fs::canonicalize(&record.dir).unwrap();
    let expected = Vocabulary::for_request(&record, &operator, "Arc<Cp>", "stop_ack").0;
    let (mut second, new) = begin_vocabulary(&mut rig, "new-metadata");
    assert_eq!(
        new, expected,
        "the next press must see published name and directory"
    );
    cancel(&mut rig, "new-metadata", &mut second);
    drop(writer);
}

#[test]
fn published_registry_removal_refuses_dictation_before_asr() {
    let mut rig = Rig::new();
    let mut service = rig.begin("before-removal", "phone", "before-removal");
    cancel(&mut rig, "before-removal", &mut service);
    let mut writer = Registry::load_or_create(&rig.cfg.registry_path).unwrap();
    assert!(writer.remove("resident").unwrap());
    rig.send(start("after-removal", "phone", "after-removal"), &[]);
    rig.asr.set_nonblocking(true).unwrap();
    wait(
        "a refusal or unexpected ASR admission after published removal",
        || {
            match rig.asr.accept() {
                Ok(_) => return Err("unexpected ASR admission after published removal".into()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
            }
            Ok(rig.link.sent().iter().any(|message| matches!(message, CpToTun::Direct { frame, .. } if frame.kind == DICTATION_FAILED)).then_some(()))
        },
    );
    exact_registry_failure(&mut rig, "after-removal", "refused");
    drop(writer);
}

#[test]
fn absent_registry_row_is_exact_correlated_refused() {
    let mut rig = Rig::new();
    let mut writer = Registry::load_or_create(&rig.cfg.registry_path).unwrap();
    assert!(writer.remove("resident").unwrap());
    rig.send(start("absent-row", "phone", "absent-row"), &[]);
    exact_registry_failure(&mut rig, "absent-row", "refused");
}

#[test]
fn missing_registry_file_is_exact_correlated_refused_without_creation() {
    let mut rig = Rig::new();
    let _held = proto::lockfile::exclusive(
        &proto::lockfile::sibling(&rig.cfg.registry_path, ".lock"),
        true,
    )
    .unwrap();
    std::fs::rename(
        &rig.cfg.registry_path,
        rig.cfg.registry_path.with_extension("saved"),
    )
    .unwrap();
    rig.send(start("missing-file", "phone", "missing-file"), &[]);
    exact_registry_failure(&mut rig, "missing-file", "refused");
    assert!(!rig.cfg.registry_path.exists());
}

#[test]
fn invalid_registry_json_is_exact_correlated_busy() {
    let mut rig = Rig::new();
    let _held = proto::lockfile::exclusive(
        &proto::lockfile::sibling(&rig.cfg.registry_path, ".lock"),
        true,
    )
    .unwrap();
    proto::lockfile::write_replacing(
        &rig.cfg.registry_path,
        r#"{"resident":{"created_at":"PRIVATE_CORRUPT_SENTINEL"}}"#,
    )
    .unwrap();
    rig.send(start("invalid-json", "phone", "invalid-json"), &[]);
    exact_registry_failure(&mut rig, "invalid-json", "busy");
}

#[test]
fn registry_io_error_is_exact_correlated_busy() {
    let mut rig = Rig::new();
    let _held = proto::lockfile::exclusive(
        &proto::lockfile::sibling(&rig.cfg.registry_path, ".lock"),
        true,
    )
    .unwrap();
    std::fs::rename(
        &rig.cfg.registry_path,
        rig.cfg.registry_path.with_extension("saved"),
    )
    .unwrap();
    std::fs::create_dir(&rig.cfg.registry_path).unwrap();
    rig.send(start("io-error", "phone", "io-error"), &[]);
    exact_registry_failure(&mut rig, "io-error", "busy");
}

#[test]
fn dictation_progress_and_cancel_complete_while_local_registry_gate_is_held() {
    let mut rig = Rig::new();
    let held = testing::hold_registry_lock(&rig.cp);
    let mut service = rig.begin("held", "phone", "held-nonce");
    rig.send(
        DictationIngress::Chunk {
            ingress_id: "held".into(),
            chunk_seq: 0,
        },
        &[0; 64],
    );
    assert_eq!(
        packet::<AsrCommand>(&mut service),
        (
            AsrCommand::Append {
                ingress_id: "held".into(),
                chunk_seq: 0,
            },
            vec![0; 64],
        )
    );
    write_packet(
        &mut service,
        &AsrEvent::Partial {
            ingress_id: "held".into(),
            revision: 1,
            text: "held progress".into(),
            audio_through_ms: 2,
        },
        &[],
    )
    .unwrap();
    rig.wait_for_direct(DICTATION_PARTIAL, "same");
    let results = rig.link.sent();
    let partials: Vec<_> = results
        .iter()
        .filter_map(|message| match message {
            CpToTun::Direct { device_id, frame } if frame.kind == DICTATION_PARTIAL => {
                Some((device_id, frame))
            }
            _ => None,
        })
        .collect();
    assert_eq!(partials.len(), 1);
    assert_eq!(partials[0].0, "phone");
    assert_eq!(partials[0].1.model_id.as_deref(), Some("resident"));
    assert_eq!(
        partials[0].1.body.as_ref().unwrap(),
        &serde_json::json!({
            "model_id": "resident", "request_id": "same", "revision": 1,
            "text": "held progress", "audio_through_ms": 2,
        })
    );
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "held".into(),
        },
        &[],
    );
    rig.terminal("held");
    eof(&mut service);
    drop(held);
}

#[test]
fn revised_partial_and_distinct_final_are_direct_and_leave_all_trace_files_unchanged() {
    let mut rig = Rig::new();
    testing::record_trace(
        &rig.cp,
        "resident",
        serde_json::json!({"type":"text", "text":"prior"}),
    )
    .unwrap();
    rig.link.drain();
    let before = channel_files(&rig.cfg.store_dir);
    assert!(
        !before.is_empty(),
        "the trace snapshot must contain the pre-existing record"
    );
    let mut service = rig.begin("i1", "phone", "n1");
    rig.send(
        DictationIngress::Chunk {
            ingress_id: "i1".into(),
            chunk_seq: 0,
        },
        &[0; 64],
    );
    assert_eq!(
        packet::<AsrCommand>(&mut service),
        (
            AsrCommand::Append {
                ingress_id: "i1".into(),
                chunk_seq: 0
            },
            vec![0; 64]
        )
    );
    for (revision, text) in [(1, "first"), (2, "revised")] {
        write_packet(
            &mut service,
            &AsrEvent::Partial {
                ingress_id: "i1".into(),
                revision,
                text: text.into(),
                audio_through_ms: 2,
            },
            &[],
        )
        .unwrap();
        wait("the partial revision", || {
            Ok(rig.link.sent().iter().any(|m| matches!(m, CpToTun::Direct { frame, .. } if frame.kind == DICTATION_PARTIAL && frame.body.as_ref().unwrap()["revision"] == revision)).then_some(()))
        });
    }
    rig.send(
        DictationIngress::Finish {
            ingress_id: "i1".into(),
            chunk_seq: 1,
        },
        &[],
    );
    assert!(matches!(
        packet::<AsrCommand>(&mut service).0,
        AsrCommand::Finish { .. }
    ));
    write_packet(
        &mut service,
        &AsrEvent::Final {
            ingress_id: "i1".into(),
            revision: 3,
            text: "different final".into(),
        },
        &[],
    )
    .unwrap();
    rig.terminal("i1");
    eof(&mut service);
    rig.wait_for_direct(DICTATION_FINAL, "same");
    let results: Vec<_> = rig
        .link
        .sent()
        .into_iter()
        .filter(|m| matches!(m, CpToTun::Direct { .. }))
        .collect();
    assert_eq!(results.len(), 3);
    for (i, msg) in results.iter().enumerate() {
        let CpToTun::Direct { device_id, frame } = msg else {
            unreachable!()
        };
        assert_eq!(device_id, "phone");
        assert_eq!(frame.seq, 0);
        assert_eq!(frame.model_id.as_deref(), Some("resident"));
        let body = frame.body.as_ref().unwrap();
        assert_eq!(body["request_id"], "same");
        assert_eq!(body["model_id"], "resident");
        assert_eq!(body["text"], ["first", "revised", "different final"][i]);
    }
    assert_eq!(channel_files(&rig.cfg.store_dir), before);
    assert!(!rig.link.sent().iter().any(
        |m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind.starts_with("dictation_"))
    ));
    rig.reusable();
}

#[test]
fn signed_identity_is_checked_and_nonce_is_independently_spent_without_trace_refusals() {
    let mut rig = Rig::new();
    let before = channel_files(&rig.cfg.store_dir);
    let mut service = rig.begin("one", "phone", "spent");
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "one".into(),
        },
        &[],
    );
    rig.terminal("one");
    eof(&mut service);
    rig.send(start("replay", "phone", "spent"), &[]);
    rig.terminal("replay");
    rig.failure("same", "admission", "refused");
    for mode in ["stale", "mismatch", "absent", "malformed", "rekinded"] {
        let mut command = start(mode, "phone", mode);
        if let DictationIngress::Start {
            frame, request_id, ..
        } = &mut command
        {
            // Use a real envelope resident so an accidental trace refusal changes the store
            // snapshot.
            frame.model_id = Some("other".into());
            let mut payload: serde_json::Value =
                serde_json::from_str(frame.body.as_ref().unwrap()["payload"].as_str().unwrap())
                    .unwrap();
            match mode {
                "stale" => payload["issued_at"] = 1.into(),
                "mismatch" => *request_id = "forged".into(),
                "absent" => payload["model_id"] = "absent".into(),
                "malformed" => payload["unknown"] = true.into(),
                "rekinded" => frame.kind = "stop".into(),
                _ => unreachable!(),
            }
            frame.body.as_mut().unwrap()["payload"] = payload.to_string().into();
        }
        rig.send(command, &[]);
        rig.terminal(mode);
    }
    let answers: Vec<_> = rig
        .link
        .sent()
        .into_iter()
        .filter(|m| matches!(m, CpToTun::Direct { .. }))
        .collect();
    assert_eq!(
        answers.len(),
        4,
        "malformed/re-kinded starts have no trusted correlation"
    );
    assert_eq!(channel_files(&rig.cfg.store_dir), before);
    rig.reusable();
}

#[test]
fn upload_abuse_is_terminal_and_releases_the_service() {
    for mode in [
        "duplicate",
        "order",
        "odd",
        "total",
        "finish_twice",
        "body_finish",
    ] {
        let mut rig = Rig::new();
        let mut service = rig.begin("bad", "phone", mode);
        match mode {
            "duplicate" => {
                rig.send(
                    DictationIngress::Chunk {
                        ingress_id: "bad".into(),
                        chunk_seq: 0,
                    },
                    &[0; 2],
                );
                rig.send(
                    DictationIngress::Chunk {
                        ingress_id: "bad".into(),
                        chunk_seq: 0,
                    },
                    &[0; 2],
                );
            }
            "order" => rig.send(
                DictationIngress::Chunk {
                    ingress_id: "bad".into(),
                    chunk_seq: 1,
                },
                &[0; 2],
            ),
            "odd" => rig.send(
                DictationIngress::Chunk {
                    ingress_id: "bad".into(),
                    chunk_seq: 0,
                },
                &[0],
            ),
            "total" => {
                for seq in 0..=(DICTATION_MAX_PCM_BYTES / DICTATION_MAX_BODY_BYTES) as u32 {
                    rig.send(
                        DictationIngress::Chunk {
                            ingress_id: "bad".into(),
                            chunk_seq: seq,
                        },
                        &vec![0; DICTATION_MAX_BODY_BYTES],
                    );
                    if seq < (DICTATION_MAX_PCM_BYTES / DICTATION_MAX_BODY_BYTES) as u32 {
                        let _ = packet::<AsrCommand>(&mut service);
                    }
                }
            }
            "finish_twice" => {
                rig.send(
                    DictationIngress::Finish {
                        ingress_id: "bad".into(),
                        chunk_seq: 0,
                    },
                    &[],
                );
                rig.send(
                    DictationIngress::Finish {
                        ingress_id: "bad".into(),
                        chunk_seq: 0,
                    },
                    &[],
                );
            }
            "body_finish" => rig.send(
                DictationIngress::Finish {
                    ingress_id: "bad".into(),
                    chunk_seq: 0,
                },
                &[0; 2],
            ),
            _ => unreachable!(),
        }
        rig.terminal("bad");
        rig.failure("same", "upload", "refused");
        eof(&mut service);
        rig.reusable();
    }
}

#[test]
fn identical_client_ids_on_two_devices_cannot_redirect_audio_cancel_or_results() {
    let mut rig = Rig::new();
    let mut a = rig.begin("a", "A", "a");
    let mut b = rig.begin("b", "B", "b");
    rig.send(
        DictationIngress::Chunk {
            ingress_id: "b".into(),
            chunk_seq: 0,
        },
        &[7; 32],
    );
    assert_eq!(packet::<AsrCommand>(&mut b).1, vec![7; 32]);
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "a".into(),
        },
        &[],
    );
    rig.terminal("a");
    eof(&mut a);
    rig.send(
        DictationIngress::Finish {
            ingress_id: "b".into(),
            chunk_seq: 1,
        },
        &[],
    );
    let _ = packet::<AsrCommand>(&mut b);
    write_packet(
        &mut b,
        &AsrEvent::Final {
            ingress_id: "b".into(),
            revision: 1,
            text: "B only".into(),
        },
        &[],
    )
    .unwrap();
    rig.terminal("b");
    eof(&mut b);
    rig.wait_for_direct(DICTATION_FINAL, "same");
    let results = rig.link.sent();
    assert_eq!(results.len(), 1);
    assert!(
        matches!(&results[0],CpToTun::Direct{device_id,frame} if device_id=="B" && frame.body.as_ref().unwrap()["text"]=="B only")
    );
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "unknown".into(),
        },
        &[],
    );
    rig.terminal("unknown");
    rig.reusable();
}

#[test]
fn bad_service_events_release_the_binding_and_cannot_supply_a_recipient() {
    for mode in [
        "wrong_id",
        "early_final",
        "revision",
        "position",
        "malformed",
        "eof",
        "busy",
    ] {
        let mut rig = Rig::new();
        let mut service = rig.begin("s", "phone", mode);
        let event = match mode {
            "wrong_id" => AsrEvent::Partial {
                ingress_id: "someone-else".into(),
                revision: 1,
                text: "private".into(),
                audio_through_ms: 0,
            },
            "early_final" => AsrEvent::Final {
                ingress_id: "s".into(),
                revision: 1,
                text: "private".into(),
            },
            "revision" => AsrEvent::Partial {
                ingress_id: "s".into(),
                revision: 0,
                text: "private".into(),
                audio_through_ms: 0,
            },
            "position" => AsrEvent::Partial {
                ingress_id: "s".into(),
                revision: 1,
                text: "private".into(),
                audio_through_ms: 1,
            },
            "busy" => AsrEvent::Failed {
                ingress_id: "s".into(),
                stage: DictationFailureStage::Admission,
                reason: DictationFailureReason::Busy,
            },
            _ => AsrEvent::Final {
                ingress_id: "s".into(),
                revision: 1,
                text: "unused".into(),
            },
        };
        if mode == "eof" {
            service.shutdown(Shutdown::Both).unwrap();
        } else if mode == "malformed" {
            use std::io::Write;
            service.write_all(&[0, 0, 0, 1, b'{']).unwrap();
        } else {
            write_packet(&mut service, &event, &[]).unwrap();
        }
        rig.terminal("s");
        rig.failure(
            "same",
            if mode == "busy" {
                "admission"
            } else {
                "partial"
            },
            if mode == "busy" {
                "busy"
            } else {
                "unavailable"
            },
        );
        if mode != "eof" {
            eof(&mut service);
        }
        assert_eq!(rig.link.sent().len(), 1);
        rig.reusable();
    }
}

#[test]
fn cancel_relay_eof_deadline_and_shutdown_close_readers_before_terminal() {
    for mode in ["cancel", "relay_eof", "deadline", "shutdown"] {
        let mut rig = Rig::new();
        let mut service = rig.begin("s", "phone", mode);
        rig.send(
            DictationIngress::Finish {
                ingress_id: "s".into(),
                chunk_seq: 0,
            },
            &[],
        );
        assert!(matches!(
            packet::<AsrCommand>(&mut service).0,
            AsrCommand::Finish { .. }
        ));
        match mode {
            "cancel" => rig.send(
                DictationIngress::Cancel {
                    ingress_id: "s".into(),
                },
                &[],
            ),
            "relay_eof" => {
                rig.relay.shutdown(Shutdown::Both).unwrap();
            }
            "deadline" => {
                testing::advance_dictation_clock(&rig.cp, DICTATION_FINAL_DEADLINE_MS + 1)
            }
            "shutdown" => testing::shutdown(&rig.cp),
            _ => unreachable!(),
        }
        if mode == "cancel" || mode == "deadline" || mode == "shutdown" {
            rig.terminal("s");
        }
        eof(&mut service);
        if mode == "relay_eof" {
            rig.relay = accept(&rig.listener);
        }
        if mode != "shutdown" {
            rig.reusable();
        }
        let answers = rig.link.sent();
        assert_eq!(answers.len(), usize::from(mode == "deadline"));
        if mode == "deadline" {
            rig.failure("same", "final", "timeout");
        }
    }
}

#[test]
fn every_terminal_phone_outcome_follows_cleanup_and_its_wire_terminal() {
    for mode in ["final", "upload", "service", "deadline", "admission"] {
        let mut rig = Rig::new();
        let mut service = if mode == "admission" {
            None
        } else {
            Some(rig.begin("s", "phone", mode))
        };
        if mode == "final" || mode == "deadline" {
            rig.send(
                DictationIngress::Finish {
                    ingress_id: "s".into(),
                    chunk_seq: 0,
                },
                &[],
            );
            let _ = packet::<AsrCommand>(service.as_mut().unwrap());
        }
        let relay = std::sync::Mutex::new(rig.relay.try_clone().unwrap());
        relay
            .lock()
            .unwrap()
            .set_read_timeout(Some(WAIT / 2))
            .unwrap();
        let observed_service =
            std::sync::Mutex::new(service.as_ref().map(|s| s.try_clone().unwrap()));
        let (observed, receiver) = std::sync::mpsc::channel();
        testing::before_dictation_direct(
            &rig.cp,
            Some(Arc::new(move || {
                let observation = (|| {
                    if let Some(service) = observed_service.lock().unwrap().as_mut() {
                        let mut bytes = Vec::new();
                        service.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
                    }
                    read_packet::<_, DictationEgress>(
                        &mut *relay.lock().unwrap(),
                        DICTATION_MAX_HEADER_BYTES,
                        0,
                    )
                    .map(|p| p.0)
                    .map_err(|e| e.to_string())
                })();
                observed.send(observation).unwrap();
            })),
        );
        match mode {
            "final" => write_packet(
                service.as_mut().unwrap(),
                &AsrEvent::Final {
                    ingress_id: "s".into(),
                    revision: 1,
                    text: "final".into(),
                },
                &[],
            )
            .unwrap(),
            "upload" => rig.send(
                DictationIngress::Chunk {
                    ingress_id: "s".into(),
                    chunk_seq: 1,
                },
                &[0; 2],
            ),
            "service" => service.as_mut().unwrap().shutdown(Shutdown::Both).unwrap(),
            "deadline" => {
                testing::advance_dictation_clock(&rig.cp, DICTATION_FINAL_DEADLINE_MS + 1)
            }
            "admission" => {
                let mut command = start("s", "phone", "stale");
                if let DictationIngress::Start { frame, .. } = &mut command {
                    let mut payload: serde_json::Value = serde_json::from_str(
                        frame.body.as_ref().unwrap()["payload"].as_str().unwrap(),
                    )
                    .unwrap();
                    payload["issued_at"] = 1.into();
                    frame.body.as_mut().unwrap()["payload"] = payload.to_string().into();
                }
                rig.send(command, &[]);
            }
            _ => unreachable!(),
        }
        let terminal = wait(
            "wire Terminal before terminal Direct enqueue",
            || match receiver.try_recv() {
                Ok(v) => Ok(Some(v)),
                Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
                Err(e) => Err(e.to_string()),
            },
        );
        testing::before_dictation_direct(&rig.cp, None);
        assert_eq!(
            terminal,
            Ok(DictationEgress::Terminal {
                ingress_id: "s".into()
            }),
            "{mode}"
        );
        wait("the terminal direct enqueue", || {
            Ok((!rig.link.sent().is_empty()).then_some(()))
        });
        assert_eq!(rig.link.sent().len(), 1);
        rig.reusable();
    }
}

#[test]
fn shutdown_acknowledges_every_active_request_before_closing_the_relay() {
    let mut rig = Rig::new();
    let mut a = rig.begin("a", "phone", "a");
    let mut b = rig.begin("b", "phone", "b");
    testing::shutdown(&rig.cp);
    let mut ids = vec![
        packet::<DictationEgress>(&mut rig.relay).0,
        packet::<DictationEgress>(&mut rig.relay).0,
    ];
    ids.sort_by_key(|e| match e {
        DictationEgress::Terminal { ingress_id } => ingress_id.clone(),
    });
    assert_eq!(
        ids,
        vec![
            DictationEgress::Terminal {
                ingress_id: "a".into()
            },
            DictationEgress::Terminal {
                ingress_id: "b".into()
            }
        ]
    );
    eof(&mut a);
    eof(&mut b);
    eof(&mut rig.relay);
    assert!(rig.link.sent().is_empty());
}

#[test]
fn ordinary_stop_completes_while_the_asr_writer_remains_stalled() {
    let mut rig = Rig::new();
    let mut service = rig.begin("stalled", "phone", "overlap-begin");
    // Stay below writer capacity and the PCM ceiling, but fill the Unix send buffer while the
    // fake reads no Append packets.
    for seq in 0..32 {
        rig.send(
            DictationIngress::Chunk {
                ingress_id: "stalled".into(),
                chunk_seq: seq,
            },
            &[0; 65_536],
        );
    }
    wait("a live ASR write stalled on the non-reading peer", || {
        Ok((testing::dictation_writes_in_progress(&rig.cp) > 0).then_some(()))
    });
    let payload = serde_json::json!({"action":"stop","model_id":"other","nonce":"overlap","issued_at":proto::frame::now_ms()});
    testing::deliver(
        &rig.cp,
        proto::link::TunToCp::Inbound {
            device_id: "phone".into(),
            frame: frame(
                "control",
                Some("other"),
                "stop",
                serde_json::json!({"payload":payload.to_string(),"sig":"verified"}),
            ),
        },
    )
    .unwrap();
    wait("Stop acknowledgement during the live ASR stall", || {
        Ok(rig
            .link
            .bodies("stop_ack")
            .iter()
            .any(|b| b["nonce"] == "overlap")
            .then_some(()))
    });
    assert!(
        testing::dictation_writes_in_progress(&rig.cp) > 0,
        "the ASR stall ended before Stop completed"
    );
    let mut byte = [0];
    rig.relay.set_nonblocking(true).unwrap();
    assert_eq!(
        rig.relay.read(&mut byte).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "the dictation session already terminated"
    );
    rig.relay.set_nonblocking(false).unwrap();
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "stalled".into(),
        },
        &[],
    );
    rig.terminal("stalled");
    assert_eq!(
        testing::dictation_writes_in_progress(&rig.cp),
        0,
        "Terminal preceded writer cleanup"
    );
    eof(&mut service);
    rig.reusable();
}

#[test]
fn service_loss_after_accepted_finish_is_final_unavailable() {
    let mut rig = Rig::new();
    let mut service = rig.begin("s", "phone", "final-service-loss");
    rig.send(
        DictationIngress::Finish {
            ingress_id: "s".into(),
            chunk_seq: 0,
        },
        &[],
    );
    assert!(matches!(
        packet::<AsrCommand>(&mut service).0,
        AsrCommand::Finish { .. }
    ));
    service.shutdown(Shutdown::Both).unwrap();
    rig.terminal("s");
    rig.failure("same", "final", "unavailable");
    rig.reusable();
}

#[test]
fn vocabulary_has_deterministic_priority_unicode_deduplication_and_utf8_caps() {
    std::fs::create_dir_all("../../tmp/t").unwrap();
    let dir = tempfile::Builder::new()
        .prefix("vocab-")
        .tempdir_in("../../tmp/t")
        .unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    testing::register_resident_at(&cfg.registry_path, "resident", ResidentState::Stopped);
    let cp = CpBuilder::new(dir.path()).open();
    let mut record = testing::resident_record(&cp, "resident").unwrap().unwrap();
    record.name = "Resident Name".into();
    record.dir = dir
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("Workspace");
    std::fs::create_dir(&record.dir).unwrap();
    for name in ["zeta.rs", "Alpha.ts"] {
        std::fs::write(record.dir.join(name), "not read").unwrap();
    }
    let operator = dir.path().join("operator.txt");
    std::fs::write(
        &operator,
        format!("  Tunel  \nTUNEL\nÄther\näTHER\n{}\n", "é".repeat(65)),
    )
    .unwrap();
    let terms = Vocabulary::for_request(
        &record,
        &operator,
        "Arc<Cp> Tunel stop_ack",
        "stop_ack VecDeque",
    )
    .0;
    assert_eq!(&terms[..4], &["Tunel", "Äther", "Resident Name", ".."]);
    assert!(terms.iter().position(|x| x == "Alpha.ts") < terms.iter().position(|x| x == "zeta.rs"));
    assert!(terms.iter().position(|x| x == "Arc") < terms.iter().position(|x| x == "VecDeque"));
    assert_eq!(
        terms.iter().filter(|x| x.to_lowercase() == "tunel").count(),
        1
    );
    std::fs::write(
        &operator,
        (0..300)
            .map(|i| format!("{i:03}{}\n", "x".repeat(120)))
            .collect::<String>(),
    )
    .unwrap();
    let terms = Vocabulary::for_request(&record, &operator, "left", "right").0;
    assert!(terms.len() <= DICTATION_VOCABULARY_MAX_TERMS);
    assert!(terms
        .iter()
        .all(|t| t.len() <= DICTATION_VOCABULARY_TERM_MAX_BYTES));
    assert!(terms.iter().map(String::len).sum::<usize>() <= DICTATION_VOCABULARY_MAX_BYTES);
    assert_eq!(terms[0], format!("000{}", "x".repeat(120)));
}

#[test]
fn outbox_coalesces_only_matching_partials_and_never_evicts_stop_ack_for_new_direct() {
    let partial = |device: &str, request: &str, revision: u64| CpToTun::Direct {
        device_id: device.into(),
        frame: frame(
            "control",
            Some("resident"),
            DICTATION_PARTIAL,
            serde_json::json!({"model_id":"resident","request_id":request,"revision":revision,"text":"ephemeral"}),
        ),
    };
    let mut q = std::collections::VecDeque::new();
    assert!(testing::enqueue_dictation(&mut q, partial("A", "one", 1)));
    assert!(testing::enqueue_dictation(&mut q, partial("A", "one", 2)));
    assert!(testing::enqueue_dictation(&mut q, partial("B", "one", 1)));
    assert!(testing::enqueue_dictation(&mut q, partial("A", "two", 1)));
    assert_eq!(q.len(), 3);
    q.clear();
    for _ in 0..tunel_cp::daemon::OUTBOX_CAP {
        testing::enqueue(
            &mut q,
            CpToTun::Deliver {
                channel: "control".into(),
                frame: frame("control", None, "stop_ack", serde_json::json!({})),
            },
        );
    }
    assert!(!testing::enqueue_dictation(&mut q, partial("A", "one", 3)));
    assert!(q
        .iter()
        .all(|m| matches!(m,CpToTun::Deliver{frame,..} if frame.kind=="stop_ack")));
    q.pop_back();
    testing::enqueue_dictation(&mut q, partial("A", "one", 4));
    testing::enqueue(
        &mut q,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: frame("control", None, "stop_ack", serde_json::json!({})),
        },
    );
    assert!(q
        .iter()
        .all(|m| matches!(m,CpToTun::Deliver{frame,..} if frame.kind=="stop_ack")));
}

#[test]
fn missing_service_and_global_capacity_are_bounded_admission_failures() {
    let mut rig = Rig::new();
    let socket = asr_socket_under(&rig.cfg.store_dir);
    let moved = socket.with_extension("away");
    std::fs::rename(&socket, &moved).unwrap();
    rig.send(start("missing", "phone", "missing"), &[]);
    rig.terminal("missing");
    rig.failure("same", "admission", "unavailable");
    let failures_before_busy = rig
        .link
        .sent()
        .iter()
        .filter(|message| {
            matches!(message, CpToTun::Direct { frame, .. } if frame.kind == DICTATION_FAILED)
        })
        .count();
    std::fs::rename(&moved, &socket).unwrap();
    let mut services = Vec::new();
    for i in 0..DICTATION_MAX_ACTIVE_CAPABILITIES {
        services.push(rig.begin(&format!("active-{i}"), "phone", &format!("active-{i}")));
    }
    rig.send(start("busy", "phone", "busy"), &[]);
    rig.terminal("busy");
    let last = wait(
        "the capacity failure after the missing-service failure",
        || {
            let failures = rig
                .link
                .sent()
                .into_iter()
                .filter_map(|message| match message {
                    CpToTun::Direct { frame, .. } if frame.kind == DICTATION_FAILED => frame.body,
                    _ => None,
                })
                .collect::<Vec<_>>();
            Ok((failures.len() > failures_before_busy)
                .then(|| failures[failures_before_busy].clone()))
        },
    );
    assert_eq!(last["stage"], "admission");
    assert_eq!(last["reason"], "busy");
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "active-0".into(),
        },
        &[],
    );
    rig.terminal("active-0");
    eof(&mut services[0]);
    rig.reusable();
}

#[test]
fn a_stalled_service_writer_fails_busy_without_stalling_stop_or_retaining_pcm() {
    let mut rig = Rig::new();
    let mut service = rig.begin("stalled", "phone", "stalled");
    // One MiB fits below the audio ceiling but exceeds the Unix send buffer plus the 64-packet
    // writer. The fake reads no Append packets.
    for seq in 0..128 {
        rig.send(
            DictationIngress::Chunk {
                ingress_id: "stalled".into(),
                chunk_seq: seq,
            },
            &[0; 8192],
        );
    }
    rig.terminal("stalled");
    rig.failure("same", "upload", "busy");
    eof(&mut service);
    let nonce = "stop-under-dictation";
    let payload = serde_json::json!({"action":"stop","model_id":"other","nonce":nonce,"issued_at":proto::frame::now_ms()});
    testing::deliver(
        &rig.cp,
        proto::link::TunToCp::Inbound {
            device_id: "phone".into(),
            frame: frame(
                "control",
                Some("other"),
                "stop",
                serde_json::json!({"payload":payload.to_string(),"sig":"verified"}),
            ),
        },
    )
    .unwrap();
    wait("Stop ack while ASR is stalled", || {
        Ok(rig
            .link
            .bodies("stop_ack")
            .iter()
            .any(|b| b["nonce"] == nonce)
            .then_some(()))
    });
    rig.reusable();
}

#[test]
fn service_fields_cannot_override_the_signed_result_binding() {
    let mut rig = Rig::new();
    let mut service = rig.begin("s", "phone", "recipient");
    let event = serde_json::json!({"op":"partial","ingress_id":"s","revision":1,"text":"private","audio_through_ms":0,"device_id":"attacker","model_id":"other","request_id":"forged"});
    write_packet(&mut service, &event, &[]).unwrap();
    wait("the bound partial", || {
        Ok((rig.link.sent().len() == 1).then_some(()))
    });
    let messages = rig.link.sent();
    assert!(
        matches!(&messages[0],CpToTun::Direct{device_id,frame} if device_id=="phone" && frame.model_id.as_deref()==Some("resident") && frame.body.as_ref().unwrap()["request_id"]=="same")
    );
    rig.send(
        DictationIngress::Cancel {
            ingress_id: "s".into(),
        },
        &[],
    );
    rig.terminal("s");
    eof(&mut service);
    rig.reusable();
}

#[test]
fn stop_ack_precedes_queued_dictation_results_without_reordering_durable_records() {
    let mut q = std::collections::VecDeque::new();
    let partial = CpToTun::Direct {
        device_id: "phone".into(),
        frame: frame(
            "control",
            Some("resident"),
            DICTATION_PARTIAL,
            serde_json::json!({"request_id":"r"}),
        ),
    };
    testing::enqueue_dictation(&mut q, partial);
    let record = frame("control", None, "trace", serde_json::json!({}));
    testing::enqueue(
        &mut q,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: record,
        },
    );
    testing::enqueue(
        &mut q,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: frame("control", None, "stop_ack", serde_json::json!({})),
        },
    );
    let kinds: Vec<_> = q
        .iter()
        .map(|m| match m {
            CpToTun::Direct { frame, .. } | CpToTun::Deliver { frame, .. } => frame.kind.as_str(),
            _ => panic!(),
        })
        .collect();
    assert_eq!(kinds, vec!["trace", "stop_ack", DICTATION_PARTIAL]);
}

#[test]
fn a_dropped_final_still_releases_the_service_and_never_becomes_a_stored_retry() {
    let mut rig = Rig::new();
    let before = channel_files(&rig.cfg.store_dir);
    for _ in 0..tunel_cp::daemon::OUTBOX_CAP {
        testing::queue_dictation_fixture(
            &rig.cp,
            CpToTun::Deliver {
                channel: "control".into(),
                frame: frame("control", None, "stop_ack", serde_json::json!({})),
            },
        );
    }
    let mut service = rig.begin("s", "phone", "drop");
    rig.send(
        DictationIngress::Finish {
            ingress_id: "s".into(),
            chunk_seq: 0,
        },
        &[],
    );
    let _ = packet::<AsrCommand>(&mut service);
    write_packet(
        &mut service,
        &AsrEvent::Final {
            ingress_id: "s".into(),
            revision: 1,
            text: "never persisted".into(),
        },
        &[],
    )
    .unwrap();
    rig.terminal("s");
    eof(&mut service);
    let sent = rig.link.sent();
    assert_eq!(sent.len(), tunel_cp::daemon::OUTBOX_CAP);
    assert!(sent
        .iter()
        .all(|m| matches!(m,CpToTun::Deliver{frame,..} if frame.kind=="stop_ack")));
    assert_eq!(channel_files(&rig.cfg.store_dir), before);
    rig.reusable();
    assert_eq!(rig.link.sent().len(), sent.len());
}

#[test]
fn vocabulary_skips_invalid_lines_and_oversized_terms_and_never_recurses_or_reads_past_file_cap() {
    std::fs::create_dir_all("../../tmp/t").unwrap();
    let dir = tempfile::Builder::new()
        .prefix("words-")
        .tempdir_in("../../tmp/t")
        .unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    testing::register_resident_at(&cfg.registry_path, "r", ResidentState::Stopped);
    let cp = CpBuilder::new(dir.path()).open();
    let mut record = testing::resident_record(&cp, "r").unwrap().unwrap();
    record.dir = dir.path().join("source");
    std::fs::create_dir(&record.dir).unwrap();
    std::fs::create_dir(record.dir.join("nested")).unwrap();
    std::fs::write(record.dir.join("nested").join("recursive-secret"), "").unwrap();
    let operator = dir.path().join("operator");
    let mut bytes = b"first\n\xff\n".to_vec();
    bytes.extend_from_slice("é".repeat(65).as_bytes());
    bytes.push(b'\n');
    bytes.resize(65_536, b'\n');
    bytes.extend_from_slice(b"past-file-cap\n");
    std::fs::write(&operator, bytes).unwrap();
    let words = Vocabulary::for_request(&record, &operator, "left_token", "right_token").0;
    assert_eq!(words[0], "first");
    assert!(words.iter().any(|x| x == "nested"));
    assert!(!words
        .iter()
        .any(|x| x == "past-file-cap" || x == "recursive-secret" || x == &"é".repeat(65)));
    let missing = Vocabulary::for_request(
        &record,
        &dir.path().join("missing"),
        "left_token",
        "right_token",
    )
    .0;
    assert!(missing.iter().any(|x| x == "left_token"));
    assert!(missing.iter().any(|x| x == "right_token"));
}

#[test]
fn an_oversized_packet_is_refused_without_reading_or_allocating_its_declared_audio() {
    use std::io::Write;
    let mut rig = Rig::new();
    let mut service = rig.begin("s", "phone", "oversize");
    let header=serde_json::json!({"header":{"op":"chunk","ingress_id":"s","chunk_seq":0},"body_len":DICTATION_MAX_BODY_BYTES+1}).to_string();
    rig.relay
        .write_all(&(header.len() as u32).to_be_bytes())
        .unwrap();
    rig.relay.write_all(header.as_bytes()).unwrap();
    rig.terminal("s");
    rig.failure("same", "upload", "refused");
    eof(&mut service);
    rig.relay = accept(&rig.listener);
    rig.reusable();
}

#[test]
fn revisions_must_increase_after_an_accepted_partial_in_both_states() {
    for finalizing in [false, true] {
        let mut rig = Rig::new();
        let mut service = rig.begin("s", "phone", "revision-after-partial");
        write_packet(
            &mut service,
            &AsrEvent::Partial {
                ingress_id: "s".into(),
                revision: 1,
                text: "one".into(),
                audio_through_ms: 0,
            },
            &[],
        )
        .unwrap();
        wait("the accepted partial", || {
            Ok((rig.link.sent().len() == 1).then_some(()))
        });
        let event = if finalizing {
            rig.send(
                DictationIngress::Finish {
                    ingress_id: "s".into(),
                    chunk_seq: 0,
                },
                &[],
            );
            let _ = packet::<AsrCommand>(&mut service);
            AsrEvent::Final {
                ingress_id: "s".into(),
                revision: 1,
                text: "invalid final".into(),
            }
        } else {
            AsrEvent::Partial {
                ingress_id: "s".into(),
                revision: 1,
                text: "invalid repeat".into(),
                audio_through_ms: 0,
            }
        };
        write_packet(&mut service, &event, &[]).unwrap();
        rig.terminal("s");
        eof(&mut service);
        rig.failure(
            "same",
            if finalizing { "final" } else { "partial" },
            "unavailable",
        );
        assert_eq!(rig.link.sent().len(), 2);
        rig.reusable();
    }
}

#[test]
fn the_cp_deadline_begins_at_finish_and_does_not_expire_a_recording() {
    let mut rig = Rig::new();
    let mut service = rig.begin("s", "phone", "finish-clock");
    testing::advance_dictation_clock(&rig.cp, DICTATION_FINAL_DEADLINE_MS * 2);
    write_packet(
        &mut service,
        &AsrEvent::Partial {
            ingress_id: "s".into(),
            revision: 1,
            text: "still recording".into(),
            audio_through_ms: 0,
        },
        &[],
    )
    .unwrap();
    wait(
        "partial after the final deadline has passed while recording",
        || Ok((rig.link.sent().len() == 1).then_some(())),
    );
    rig.send(
        DictationIngress::Finish {
            ingress_id: "s".into(),
            chunk_seq: 0,
        },
        &[],
    );
    let _ = packet::<AsrCommand>(&mut service);
    testing::advance_dictation_clock(&rig.cp, DICTATION_FINAL_DEADLINE_MS + 1);
    rig.terminal("s");
    eof(&mut service);
    rig.failure("same", "final", "timeout");
    rig.reusable();
}

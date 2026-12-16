//! The dictation bridge between the ingress link and the speech service. It
//! stores nothing on disk. One supervisor thread manages every session on one
//! ingress connection, and the service reader and writer threads take no `Cp`
//! or control-link lock. Only the supervisor chooses a result's recipient and
//! applies a session's terminal transition.

use super::{commands, frame, Cp};
use crate::registry::{Registry, ResidentRecord};
use proto::action::SignedAction;
use proto::command::CommandKind;
use proto::dictation::*;
use proto::link::CpToTun;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::net::Shutdown;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(10);
const REDIAL: Duration = Duration::from_millis(250);
const EGRESS_WRITE_TIMEOUT: Duration = Duration::from_millis(100);
const OPERATOR_FILE_MAX_BYTES: u64 = 65_536;
const DIRECTORY_MAX_ENTRIES: usize = 256;

#[derive(Default)]
pub(crate) struct Bridge {
    ingress: Mutex<Option<UnixStream>>,
    #[cfg(feature = "testing")]
    pub(crate) clock_offset: std::sync::atomic::AtomicU64,
    #[cfg(feature = "testing")]
    pub(crate) before_direct: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "testing")]
    pub(crate) writing: Arc<std::sync::atomic::AtomicUsize>,
}

impl Bridge {
    /// Unblocks the ingress reader by shutting down only the read half. The
    /// write half stays open for the per-request Terminal acknowledgements
    /// sent during supervisor cleanup.
    pub(crate) fn stop_reading(&self) {
        if let Some(stream) = self.ingress.lock().expect("dictation ingress").as_ref() {
            let _ = stream.shutdown(Shutdown::Read);
        }
    }

    fn elapsed(&self, start: Instant) -> u64 {
        let elapsed = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        #[cfg(feature = "testing")]
        let elapsed = elapsed.saturating_add(self.clock_offset.load(Ordering::SeqCst));
        elapsed
    }
}

/// Prompt terms in priority order, bounded in UTF-8 bytes. The contents of the
/// sources they come from are never logged.
pub struct Vocabulary(pub Vec<String>);

impl Vocabulary {
    pub fn for_request(
        record: &ResidentRecord,
        operator_file: &Path,
        left: &str,
        right: &str,
    ) -> Self {
        let mut vocabulary = Self(Vec::new());
        let mut seen = HashSet::new();
        let mut bytes = 0;
        let mut add = |term: &str| {
            let term = term.trim();
            if !term.is_empty()
                && term.len() <= DICTATION_VOCABULARY_TERM_MAX_BYTES
                && vocabulary.0.len() < DICTATION_VOCABULARY_MAX_TERMS
                && bytes + term.len() <= DICTATION_VOCABULARY_MAX_BYTES
                && seen.insert(term.to_lowercase())
            {
                bytes += term.len();
                vocabulary.0.push(term.to_owned());
            }
        };
        // `O_NONBLOCK` keeps a misconfigured FIFO from blocking the bridge.
        // Only a regular file contributes terms, and `take` bounds both the
        // allocation and the read.
        if let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(operator_file)
        {
            if let Some(metadata) = file.metadata().ok().filter(|m| m.is_file()) {
                let mut text = Vec::new();
                if file
                    .take(OPERATOR_FILE_MAX_BYTES)
                    .read_to_end(&mut text)
                    .is_ok()
                {
                    // A last line cut off at the read ceiling is dropped, not
                    // added as a truncated term. Invalid UTF-8 skips only its
                    // own line.
                    let mut lines = text.split(|b| *b == b'\n').peekable();
                    while let Some(line) = lines.next() {
                        if metadata.len() > OPERATOR_FILE_MAX_BYTES && lines.peek().is_none() {
                            break;
                        }
                        if let Ok(line) = std::str::from_utf8(line) {
                            add(line);
                        }
                    }
                }
            }
        }
        add(&record.name);
        for component in record.dir.components() {
            if let Some(term) = component.as_os_str().to_str() {
                add(term);
            }
        }
        if let Ok(entries) = std::fs::read_dir(&record.dir) {
            let mut names: Vec<_> = entries
                .take(DIRECTORY_MAX_ENTRIES)
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            names.sort();
            for name in names {
                add(&name);
            }
        }
        // The wire schema already bounds the contexts received from a phone.
        // This helper bounds its explicit inputs too, skipping a term cut at
        // the input ceiling.
        for context in [left, right] {
            let mut end = context.len().min(DICTATION_CONTEXT_MAX_BYTES);
            while !context.is_char_boundary(end) {
                end -= 1;
            }
            let mut terms = context[..end]
                .split(|c: char| !(c.is_alphanumeric() || "_./:-".contains(c)))
                .peekable();
            while let Some(term) = terms.next() {
                if end < context.len() && terms.peek().is_none() {
                    break;
                }
                add(term);
            }
        }
        vocabulary
    }
}

/// Connects without waiting, so a full Unix accept backlog cannot delay
/// shutdown or another session's deadline. `EAGAIN` is reported as admission
/// unavailable.
fn connect(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is valid initialization for sockaddr_un; all used fields
    // are set below, and the explicit length includes the terminating NUL.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dictation socket path invalid",
        ));
    }
    address.sun_family = libc::AF_UNIX as _;
    for (out, byte) in address.sun_path.iter_mut().zip(bytes) {
        *out = *byte as _;
    }
    // SAFETY: socket creates an owned descriptor, closed on every error path.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    use std::os::fd::AsRawFd;
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    // SAFETY: address points to a fully initialized sockaddr_un of len bytes.
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            &address as *const _ as *const libc::sockaddr,
            len as _,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[derive(Clone)]
struct Binding {
    ingress_id: String,
    device_id: String,
    request_id: String,
    model_id: String,
}

type ServicePacket = (AsrCommand, Vec<u8>);

enum QueueError {
    Full,
    Disconnected,
}

struct Session {
    binding: Binding,
    stream: UnixStream,
    writer: Option<mpsc::SyncSender<ServicePacket>>,
    reader: Option<JoinHandle<()>>,
    writer_thread: Option<JoinHandle<()>>,
    events: mpsc::Receiver<AsrEvent>,
    broken: Arc<AtomicBool>,
    next_seq: u32,
    pcm_bytes: usize,
    revision: u64,
    audio_through_ms: u64,
    final_deadline: Option<u64>,
}

impl Session {
    fn open(
        binding: Binding,
        stream: UnixStream,
        start: ServicePacket,
        _bridge: &Bridge,
    ) -> io::Result<Self> {
        let mut reader_stream = stream.try_clone()?;
        let mut writer_stream = stream.try_clone()?;
        let (writer, writes) = mpsc::sync_channel::<ServicePacket>(DICTATION_RELAY_CAPACITY);
        let (events, receiver) = mpsc::sync_channel(DICTATION_RELAY_CAPACITY);
        let broken = Arc::new(AtomicBool::new(false));
        let read_broken = broken.clone();
        let reader = std::thread::Builder::new()
            .name("dictation-asr-reader".into())
            .spawn(move || loop {
                if let Ok((event, _)) =
                    read_packet::<_, AsrEvent>(&mut reader_stream, DICTATION_MAX_HEADER_BYTES, 0)
                {
                    if events.try_send(event).is_ok() {
                        continue;
                    }
                }
                read_broken.store(true, Ordering::SeqCst);
                break;
            })?;
        let write_broken = broken.clone();
        #[cfg(feature = "testing")]
        let writing = _bridge.writing.clone();
        let writer_thread = std::thread::Builder::new()
            .name("dictation-asr-writer".into())
            .spawn(move || {
                for (command, body) in writes {
                    #[cfg(feature = "testing")]
                    writing.fetch_add(1, Ordering::SeqCst);
                    let result = write_packet(&mut writer_stream, &command, &body);
                    #[cfg(feature = "testing")]
                    writing.fetch_sub(1, Ordering::SeqCst);
                    if result.is_err() {
                        write_broken.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            });
        let writer_thread = match writer_thread {
            Ok(writer) => writer,
            Err(error) => {
                let _ = stream.shutdown(Shutdown::Both);
                let _ = reader.join();
                return Err(error);
            }
        };
        let session = Self {
            binding,
            stream,
            writer: Some(writer),
            reader: Some(reader),
            writer_thread: Some(writer_thread),
            events: receiver,
            broken,
            next_seq: 0,
            pcm_bytes: 0,
            revision: 0,
            audio_through_ms: 0,
            final_deadline: None,
        };
        // Start is the first command queued on the new bounded writer. A
        // descriptor or worker failure returns only fixed metadata, never the
        // prompt.
        if session.queue(start.0, start.1).is_err() {
            return Err(io::Error::other("dictation writer unavailable"));
        }
        Ok(session)
    }

    fn stage(&self) -> DictationFailureStage {
        if self.final_deadline.is_some() {
            DictationFailureStage::Final
        } else {
            DictationFailureStage::Partial
        }
    }

    fn queue(&self, command: AsrCommand, body: Vec<u8>) -> Result<(), QueueError> {
        let Some(writer) = self.writer.as_ref() else {
            return Err(QueueError::Disconnected);
        };
        writer
            .try_send((command, body))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => QueueError::Full,
                mpsc::TrySendError::Disconnected(_) => QueueError::Disconnected,
            })
    }

    fn close(&mut self) {
        // Shuts down every cloned descriptor before joining either blocked
        // worker, then drops the sender so a writer blocked on `recv` returns
        // too.
        let _ = self.stream.shutdown(Shutdown::Both);
        self.writer.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(writer) = self.writer_thread.take() {
            let _ = writer.join();
        }
        // PCM queued for the joined writer was dropped with it.
        while self.events.try_recv().is_ok() {}
        self.pcm_bytes = 0;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

fn direct<T: Serialize>(cp: &Cp, binding: &Binding, kind: &str, payload: T) {
    if cp.shutdown.stopping() {
        return;
    }
    #[cfg(feature = "testing")]
    {
        let hook = cp
            .dictation
            .before_direct
            .lock()
            .expect("dictation direct hook")
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }
    let Ok(body) = serde_json::to_value(payload) else {
        return;
    };
    let msg = CpToTun::Direct {
        device_id: binding.device_id.clone(),
        frame: frame("control", Some(&binding.model_id), kind, body),
    };
    if !cp.outbox.dictation(msg) {
        tracing::warn!("dictation direct result dropped");
    }
}

fn failed(
    cp: &Cp,
    binding: &Binding,
    stage: DictationFailureStage,
    reason: DictationFailureReason,
) {
    direct(
        cp,
        binding,
        DICTATION_FAILED,
        DictationFailed {
            model_id: binding.model_id.clone(),
            request_id: binding.request_id.clone(),
            stage,
            reason,
        },
    );
}

struct Relay {
    stream: UnixStream,
    // A session that has already ended can still have packets in the two
    // bounded ingress queues. This holds more ids than those queues can carry,
    // without keeping an unbounded history over a long-lived daemon
    // connection.
    retired: VecDeque<String>,
}

fn terminal(relay: &mut Relay, id: &str) -> io::Result<()> {
    if relay.retired.iter().any(|old| old == id) {
        return Ok(());
    }
    relay.retired.push_back(id.to_owned());
    if relay.retired.len() > DICTATION_RELAY_CAPACITY * 2 {
        relay.retired.pop_front();
    }
    write_packet(
        &mut relay.stream,
        &DictationEgress::Terminal {
            ingress_id: id.to_owned(),
        },
        &[],
    )
}

fn end(
    cp: &Cp,
    relay: &mut Relay,
    mut session: Session,
    outcome: Option<(DictationFailureStage, DictationFailureReason)>,
) -> io::Result<()> {
    session.close();
    terminal(relay, &session.binding.ingress_id)?;
    if let Some((stage, reason)) = outcome {
        failed(cp, &session.binding, stage, reason);
    }
    Ok(())
}

fn admission(
    cp: &Cp,
    sessions: &mut HashMap<String, Session>,
    relay: &mut Relay,
    header: DictationIngress,
    body: &[u8],
) -> io::Result<()> {
    use DictationFailureReason::{Busy, Refused, Unavailable};
    use DictationFailureStage::Admission;
    let DictationIngress::Start {
        ingress_id,
        device_id,
        request_id,
        frame: original,
    } = header
    else {
        unreachable!()
    };
    let Ok(action @ SignedAction::DictateBegin(_)) =
        commands::parse_signed_command(&original, CommandKind::DictateBegin)
    else {
        tracing::warn!("dictation start refused without signed correlation");
        return terminal(relay, &ingress_id);
    };
    let SignedAction::DictateBegin(begin) = &action else {
        unreachable!()
    };
    let binding = Binding {
        ingress_id: ingress_id.clone(),
        device_id,
        request_id: begin.request_id.clone(),
        model_id: begin.model_id.clone(),
    };
    let refuse = |relay: &mut Relay, reason| {
        terminal(relay, &ingress_id)?;
        failed(cp, &binding, Admission, reason);
        Ok(())
    };
    if commands::validate_signed_command(cp, &binding.device_id, CommandKind::DictateBegin, &action)
        .is_err()
        || begin.request_id != request_id
        || !body.is_empty()
    {
        return refuse(relay, Refused);
    }
    if sessions.len() >= DICTATION_MAX_ACTIVE_CAPABILITIES {
        tracing::info!(
            stage = "admission",
            reason = "busy",
            source = "capacity",
            "dictation admission refused"
        );
        return refuse(relay, Busy);
    }
    let record = Registry::read_committed_record(&cp.cfg.registry_path, &begin.model_id);
    let record = match record {
        Ok(Some(record)) => record,
        Ok(None) => return refuse(relay, Refused),
        Err(error) => {
            if let Some(error) = error.downcast_ref::<io::Error>() {
                tracing::info!(stage = "admission", reason = "busy", source = "registry_read", class = ?error.kind(), "dictation admission refused");
            } else if let Some(error) = error.downcast_ref::<serde_json::Error>() {
                tracing::info!(stage = "admission", reason = "busy", source = "registry_read", class = ?error.classify(), "dictation admission refused");
            } else {
                tracing::info!(
                    stage = "admission",
                    reason = "busy",
                    source = "registry_read",
                    class = "other",
                    "dictation admission refused"
                );
            }
            return refuse(relay, Busy);
        }
    };
    let stream = match connect(&asr_socket_under(&cp.cfg.store_dir)) {
        Ok(stream) => stream,
        Err(_) => {
            tracing::info!(
                stage = "admission",
                reason = "unavailable",
                source = "asr_connect",
                "dictation admission refused"
            );
            return refuse(relay, Unavailable);
        }
    };
    let start = AsrCommand::Start {
        ingress_id: ingress_id.clone(),
        audio_format: DictationAudioFormat::PcmS16le16khzMono,
        language: DictationLanguage::En,
        left_context: begin.left_context.clone(),
        right_context: begin.right_context.clone(),
        vocabulary: Vocabulary::for_request(
            &record,
            &cp.dictation_vocabulary,
            &begin.left_context,
            &begin.right_context,
        )
        .0,
    };
    match Session::open(binding.clone(), stream, (start, Vec::new()), &cp.dictation) {
        Ok(session) => {
            sessions.insert(ingress_id, session);
            Ok(())
        }
        Err(_) => {
            tracing::info!(
                stage = "admission",
                reason = "unavailable",
                source = "asr_session_open",
                "dictation admission refused"
            );
            terminal(relay, &ingress_id)?;
            failed(cp, &binding, Admission, Unavailable);
            Ok(())
        }
    }
}

fn ingress(
    cp: &Cp,
    sessions: &mut HashMap<String, Session>,
    relay: &mut Relay,
    header: DictationIngress,
    body: Vec<u8>,
    now: u64,
) -> io::Result<()> {
    use DictationFailureReason::{Busy, Refused};
    use DictationFailureStage::Upload;
    let id = match &header {
        DictationIngress::Start { ingress_id, .. }
        | DictationIngress::Chunk { ingress_id, .. }
        | DictationIngress::Finish { ingress_id, .. }
        | DictationIngress::Cancel { ingress_id } => ingress_id.clone(),
    };
    if relay.retired.contains(&id) {
        return Ok(());
    }
    if matches!(&header, DictationIngress::Start { .. }) {
        if let Some(session) = sessions.remove(&id) {
            return end(cp, relay, session, Some((Upload, Refused)));
        }
        return admission(cp, sessions, relay, header, &body);
    }
    let Some(mut session) = sessions.remove(&id) else {
        return terminal(relay, &id);
    };
    let mut outcome = None;
    let command = match header {
        DictationIngress::Chunk { chunk_seq, .. } => {
            if session.final_deadline.is_some()
                || chunk_seq != session.next_seq
                || body.len() > DICTATION_MAX_BODY_BYTES
                || !body.len().is_multiple_of(DICTATION_PCM_SAMPLE_BYTES)
                || session.next_seq == u32::MAX
                || session.pcm_bytes.saturating_add(body.len()) > DICTATION_MAX_PCM_BYTES
            {
                outcome = Some((Upload, Refused));
                None
            } else {
                session.next_seq += 1;
                session.pcm_bytes += body.len();
                Some(AsrCommand::Append {
                    ingress_id: id.clone(),
                    chunk_seq,
                })
            }
        }
        DictationIngress::Finish { chunk_seq, .. } => {
            if session.final_deadline.is_some() || chunk_seq != session.next_seq || !body.is_empty()
            {
                outcome = Some((Upload, Refused));
                None
            } else {
                Some(AsrCommand::Finish {
                    ingress_id: id.clone(),
                })
            }
        }
        DictationIngress::Cancel { .. } => {
            // The cancel command is best effort. Closing the socket is what
            // ends the session at the service.
            let _ = session.queue(AsrCommand::Cancel { ingress_id: id }, Vec::new());
            return end(cp, relay, session, None);
        }
        DictationIngress::Start { .. } => unreachable!(),
    };
    if let Some(command) = command {
        let finishing = matches!(&command, AsrCommand::Finish { .. });
        match session.queue(command, body) {
            Ok(()) => {
                if finishing {
                    session.final_deadline = Some(now.saturating_add(DICTATION_FINAL_DEADLINE_MS));
                }
                sessions.insert(id, session);
                return Ok(());
            }
            Err(QueueError::Full) => outcome = Some((Upload, Busy)),
            Err(QueueError::Disconnected) => {
                outcome = Some((session.stage(), DictationFailureReason::Unavailable))
            }
        }
    }
    end(cp, relay, session, outcome)
}

fn service_event(
    cp: &Cp,
    session: &mut Session,
    event: AsrEvent,
) -> Result<Option<DictationFinal>, ()> {
    let binding = &session.binding;
    match event {
        AsrEvent::Partial {
            ingress_id,
            revision,
            text,
            audio_through_ms,
        } => {
            if ingress_id != binding.ingress_id
                || revision <= session.revision
                || audio_through_ms < session.audio_through_ms
                || audio_through_ms
                    > (session.pcm_bytes as u64 * 1000
                        / (DICTATION_PCM_SAMPLE_RATE_HZ
                            * DICTATION_PCM_SAMPLE_BYTES
                            * DICTATION_PCM_CHANNELS) as u64)
            {
                return Err(());
            }
            session.revision = revision;
            session.audio_through_ms = audio_through_ms;
            direct(
                cp,
                binding,
                DICTATION_PARTIAL,
                DictationPartial {
                    model_id: binding.model_id.clone(),
                    request_id: binding.request_id.clone(),
                    revision,
                    text,
                    audio_through_ms,
                },
            );
            Ok(None)
        }
        AsrEvent::Final {
            ingress_id,
            revision,
            text,
        } => {
            if ingress_id != binding.ingress_id
                || session.final_deadline.is_none()
                || revision <= session.revision
            {
                return Err(());
            }
            Ok(Some(DictationFinal {
                model_id: binding.model_id.clone(),
                request_id: binding.request_id.clone(),
                revision,
                text,
            }))
        }
        AsrEvent::Failed { .. } => Err(()), // supervisor handles fixed failure vocabulary
    }
}

fn poll_service(
    cp: &Cp,
    sessions: &mut HashMap<String, Session>,
    relay: &mut Relay,
    now: u64,
) -> io::Result<()> {
    let ids: Vec<_> = sessions.keys().cloned().collect();
    for id in ids {
        let mut session = sessions.remove(&id).expect("owned dictation session");
        let mut outcome = None;
        let mut final_result = None;
        if session
            .final_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            outcome = Some((
                DictationFailureStage::Final,
                DictationFailureReason::Timeout,
            ));
        } else {
            // Queued events are drained before EOF is interpreted, so a Final
            // followed by the service closing its socket still ends as Final,
            // not as a failure.
            for _ in 0..DICTATION_RELAY_CAPACITY {
                let Ok(event) = session.events.try_recv() else {
                    break;
                };
                if let AsrEvent::Failed {
                    ingress_id,
                    stage,
                    reason,
                } = event
                {
                    if ingress_id == id
                        && stage == DictationFailureStage::Admission
                        && reason == DictationFailureReason::Busy
                        && session.revision == 0
                        && session.pcm_bytes == 0
                        && session.final_deadline.is_none()
                    {
                        outcome = Some((stage, reason));
                    } else if ingress_id == id && stage == session.stage() {
                        // A service failure is one of a closed set of typed
                        // reasons, so it can never carry text or name another
                        // recipient.
                        outcome = Some((stage, reason));
                    } else {
                        outcome = Some((session.stage(), DictationFailureReason::Unavailable));
                    }
                    break;
                }
                match service_event(cp, &mut session, event) {
                    Ok(Some(result)) => {
                        final_result = Some(result);
                        break;
                    }
                    Ok(None) => {}
                    Err(()) => {
                        outcome = Some((session.stage(), DictationFailureReason::Unavailable));
                        break;
                    }
                }
            }
            if final_result.is_none() && outcome.is_none() && session.broken.load(Ordering::SeqCst)
            {
                outcome = Some((session.stage(), DictationFailureReason::Unavailable));
            }
        }
        if let Some(result) = final_result {
            session.close();
            terminal(relay, &id)?;
            direct(cp, &session.binding, DICTATION_FINAL, result);
        } else if outcome.is_some() {
            end(cp, relay, session, outcome)?;
        } else {
            sessions.insert(id, session);
        }
    }
    Ok(())
}

fn serve(cp: &Arc<Cp>, relay: UnixStream) -> io::Result<()> {
    relay.set_write_timeout(Some(EGRESS_WRITE_TIMEOUT))?;
    let mut reader = relay.try_clone()?;
    let mut relay = Relay {
        stream: relay,
        retired: VecDeque::new(),
    };
    let (packets, ingress_packets) = mpsc::sync_channel(DICTATION_RELAY_CAPACITY);
    let ingress_reader = std::thread::spawn(move || loop {
        let packet = read_packet::<_, DictationIngress>(
            &mut reader,
            DICTATION_MAX_HEADER_BYTES,
            DICTATION_MAX_BODY_BYTES,
        )
        .map_err(|e| e.kind());
        let ended = packet.is_err();
        if packets.send(packet).is_err() || ended {
            break;
        }
    });
    let mut sessions = HashMap::new();
    let epoch = Instant::now();
    let mut malformed = false;
    let result = (|| {
        while !cp.shutdown.stopping() {
            match ingress_packets.recv_timeout(TICK) {
                Ok(Ok((header, body))) => ingress(
                    cp,
                    &mut sessions,
                    &mut relay,
                    header,
                    body,
                    cp.dictation.elapsed(epoch),
                )?,
                Ok(Err(kind)) => {
                    malformed = kind == io::ErrorKind::InvalidData;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            poll_service(cp, &mut sessions, &mut relay, cp.dictation.elapsed(epoch))?;
        }
        Ok(())
    })();
    // EOF and daemon shutdown cancel the open sessions and never produce a
    // transcript.
    for (_, session) in sessions.drain() {
        let outcome = malformed.then_some((
            DictationFailureStage::Upload,
            DictationFailureReason::Refused,
        ));
        let _ = end(cp, &mut relay, session, outcome);
    }
    let _ = relay.stream.shutdown(Shutdown::Both);
    drop(ingress_packets); // also releases a full ingress-reader send
    let _ = ingress_reader.join();
    result
}

pub(crate) fn dial_loop(cp: &Arc<Cp>) {
    let path = dictation_ingress_socket_beside(&cp.cfg.tunnel_socket);
    while !cp.shutdown.stopping() {
        if let Ok(stream) = connect(&path) {
            if let Ok(clone) = stream.try_clone() {
                *cp.dictation.ingress.lock().expect("dictation ingress") = Some(clone);
                if !cp.shutdown.stopping() {
                    let _ = serve(cp, stream);
                }
                cp.dictation
                    .ingress
                    .lock()
                    .expect("dictation ingress")
                    .take();
            }
        }
        cp.shutdown.park(REDIAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_writer_that_exited_before_enqueue_is_service_loss_not_capacity_pressure() {
        for finish in [false, true] {
            std::fs::create_dir_all("../../tmp/t").unwrap();
            let dir = tempfile::tempdir_in("../../tmp/t").unwrap();
            let cp = crate::testing::CpBuilder::new(dir.path()).open();
            let (stream, mut service) = UnixStream::pair().unwrap();
            service
                .set_read_timeout(Some(proto::testing::WAIT))
                .unwrap();
            let (writer, receiver) = mpsc::sync_channel::<ServicePacket>(DICTATION_RELAY_CAPACITY);
            // The receiver is dropped before dispatch, reproducing the race in
            // which the real writer has exited but its failure flag has not yet
            // been polled.
            std::thread::spawn(move || drop(receiver)).join().unwrap();
            let (_events, events) = mpsc::sync_channel(DICTATION_RELAY_CAPACITY);
            let session = Session {
                binding: Binding {
                    ingress_id: "s".into(),
                    device_id: "phone".into(),
                    request_id: "r".into(),
                    model_id: "m".into(),
                },
                stream,
                writer: Some(writer),
                reader: None,
                writer_thread: None,
                events,
                broken: Arc::new(AtomicBool::new(true)),
                next_seq: 0,
                pcm_bytes: 0,
                revision: 0,
                audio_through_ms: 0,
                final_deadline: None,
            };
            let mut sessions = HashMap::from([("s".into(), session)]);
            let (relay, mut peer) = UnixStream::pair().unwrap();
            let mut relay = Relay {
                stream: relay,
                retired: VecDeque::new(),
            };
            let command = if finish {
                DictationIngress::Finish {
                    ingress_id: "s".into(),
                    chunk_seq: 0,
                }
            } else {
                DictationIngress::Chunk {
                    ingress_id: "s".into(),
                    chunk_seq: 0,
                }
            };
            ingress(
                &cp,
                &mut sessions,
                &mut relay,
                command,
                if finish { vec![] } else { vec![0; 2] },
                0,
            )
            .unwrap();
            assert!(sessions.is_empty());
            let _ = read_packet::<_, DictationEgress>(&mut peer, DICTATION_MAX_HEADER_BYTES, 0)
                .unwrap();
            let messages = cp.outbox.take_batch(|| true).unwrap();
            let CpToTun::Direct { frame, .. } = &messages[0] else {
                panic!("expected direct failure")
            };
            assert_eq!(
                frame.body.as_ref().unwrap()["stage"],
                "partial",
                "a rejected Finish has not entered finalizing"
            );
            assert_eq!(frame.body.as_ref().unwrap()["reason"], "unavailable");
            let mut bytes = Vec::new();
            service.read_to_end(&mut bytes).unwrap();
        }
    }
}

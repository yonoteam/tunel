//! The dictation store keeps bearer admission in memory. It retains each
//! session's last accepted chunk to recognize an exact retry after a lost HTTP
//! acknowledgement. Separate limits bound buffered HTTP bodies and queued relay
//! packets.

use axum::body::{to_bytes, Body};
use axum::http::StatusCode;
use proto::action::SignedAction;
use proto::dictation::*;
use proto::frame::Frame;
use rand::{rngs::OsRng, RngCore};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Semaphore};

pub const BODY_DEADLINE: Duration = Duration::from_secs(5);

pub enum BeginOutcome {
    Ready(DictationReady),
    Failed(DictationFailureReason),
}

pub struct RelayPacket {
    pub header: DictationIngress,
    pub body: Vec<u8>,
}

struct Session {
    ingress_id: String,
    device_id: String,
    request_id: String,
    expires: Instant,
    next_seq: u32,
    total: usize,
    last: Vec<u8>,
    finalizing: bool,
}

struct Writer {
    generation: u64,
    tx: mpsc::Sender<RelayPacket>,
    close: oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    writer: Option<Writer>,
    generation: u64,
}

/// Serialize admission and sequence checks with `try_send` under a short
/// synchronous lock. Never hold it during socket I/O or capacity waits.
#[derive(Clone)]
pub struct DictationIngressStore {
    state: Arc<Mutex<State>>,
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
    bodies: Arc<Semaphore>,
}

impl Default for DictationIngressStore {
    fn default() -> Self {
        Self::new(Instant::now)
    }
}

impl DictationIngressStore {
    fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            now: Arc::new(now),
            bodies: Arc::new(Semaphore::new(DICTATION_MAX_ACTIVE_CAPABILITIES)),
        }
    }

    #[cfg(feature = "testing")]
    pub fn with_clock(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self::new(now)
    }

    #[cfg(feature = "testing")]
    pub fn test_expire_at(&self, now: Instant) {
        self.state.lock().unwrap().expire(now);
    }

    /// The caller must verify signature, freshness and nonce through
    /// `Effect::DictateBegin`. Reparse those signed bytes, and never derive
    /// a resident or request binding from the outer frame.
    pub fn begin(&self, device_id: &str, frame: Frame) -> BeginOutcome {
        let Some(SignedAction::DictateBegin(begin)) = frame
            .body
            .as_ref()
            .and_then(|body| SignedAction::from_signed_body(body).ok())
        else {
            return BeginOutcome::Failed(DictationFailureReason::Refused);
        };
        let mut state = self.state.lock().expect("dictation store poisoned");
        state.expire((self.now)());
        if state.writer.as_ref().is_none_or(|w| w.tx.is_closed()) {
            state.disconnect();
            return BeginOutcome::Failed(DictationFailureReason::Unavailable);
        }
        if state.sessions.len() >= DICTATION_MAX_ACTIVE_CAPABILITIES
            || state
                .sessions
                .values()
                .any(|s| s.device_id == device_id && s.request_id == begin.request_id)
        {
            return BeginOutcome::Failed(DictationFailureReason::Busy);
        }
        let token = loop {
            let token = random_id();
            if !state.sessions.contains_key(&token) {
                break token;
            }
        };
        let ingress_id = loop {
            let id = random_id();
            if id != token && !state.sessions.values().any(|s| s.ingress_id == id) {
                break id;
            }
        };
        let header = DictationIngress::Start {
            ingress_id: ingress_id.clone(),
            device_id: device_id.into(),
            request_id: begin.request_id.clone(),
            frame: Box::new(frame),
        };
        // Include outer frame fields in the size check before admission, so
        // the relay never accepts a `Start` packet it cannot encode.
        if write_packet(&mut std::io::sink(), &header, &[]).is_err() {
            return BeginOutcome::Failed(DictationFailureReason::TooLarge);
        }
        match state.writer.as_ref().unwrap().tx.try_send(RelayPacket {
            header,
            body: Vec::new(),
        }) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return BeginOutcome::Failed(DictationFailureReason::Busy)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                state.disconnect();
                return BeginOutcome::Failed(DictationFailureReason::Unavailable);
            }
        }
        state.sessions.insert(
            token.clone(),
            Session {
                ingress_id,
                device_id: device_id.into(),
                request_id: begin.request_id.clone(),
                expires: (self.now)() + Duration::from_millis(DICTATION_CAPABILITY_TTL_MS),
                next_seq: 0,
                total: 0,
                last: Vec::new(),
                finalizing: false,
            },
        );
        BeginOutcome::Ready(DictationReady {
            model_id: begin.model_id,
            request_id: begin.request_id,
            token,
        })
    }

    pub fn append(&self, token: &str, seq: u32, pcm: Vec<u8>) -> StatusCode {
        let mut state = self.state.lock().expect("dictation store poisoned");
        state.expire((self.now)());
        let Some(session) = state.sessions.get(token) else {
            return StatusCode::NOT_FOUND;
        };
        if session.finalizing {
            return StatusCode::CONFLICT;
        }
        if pcm.len() > DICTATION_MAX_BODY_BYTES {
            state.cancel(token);
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
        if session.next_seq > 0 && seq == session.next_seq - 1 && pcm == session.last {
            return StatusCode::NO_CONTENT;
        }
        if seq != session.next_seq
            || !pcm.len().is_multiple_of(DICTATION_PCM_SAMPLE_BYTES)
            || seq == u32::MAX
        {
            state.cancel(token);
            return StatusCode::CONFLICT;
        }
        if session.total + pcm.len() > DICTATION_MAX_PCM_BYTES {
            state.cancel(token);
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
        let packet = RelayPacket {
            header: DictationIngress::Chunk {
                ingress_id: session.ingress_id.clone(),
                chunk_seq: seq,
            },
            body: pcm.clone(),
        };
        if !state.send(packet) {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        let session = state.sessions.get_mut(token).unwrap();
        session.next_seq += 1;
        session.total += pcm.len();
        session.last = pcm;
        StatusCode::NO_CONTENT
    }

    pub fn finish(&self, token: &str, seq: u32) -> StatusCode {
        let mut state = self.state.lock().expect("dictation store poisoned");
        state.expire((self.now)());
        let Some(session) = state.sessions.get(token) else {
            return StatusCode::NOT_FOUND;
        };
        if session.finalizing {
            return StatusCode::CONFLICT;
        }
        if session.next_seq != seq {
            state.cancel(token);
            return StatusCode::CONFLICT;
        }
        let packet = RelayPacket {
            header: DictationIngress::Finish {
                ingress_id: session.ingress_id.clone(),
                chunk_seq: seq,
            },
            body: Vec::new(),
        };
        if !state.send(packet) {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        let session = state.sessions.get_mut(token).unwrap();
        session.finalizing = true;
        session.last = Vec::new();
        StatusCode::NO_CONTENT
    }

    pub fn cancel(&self, token: &str) -> StatusCode {
        let mut state = self.state.lock().expect("dictation store poisoned");
        state.expire((self.now)());
        if !state.sessions.contains_key(token) {
            return StatusCode::NOT_FOUND;
        }
        state.cancel(token);
        StatusCode::NO_CONTENT
    }

    pub fn contains(&self, token: &str) -> bool {
        let mut state = self.state.lock().expect("dictation store poisoned");
        state.expire((self.now)());
        state.sessions.contains_key(token)
    }

    pub fn expire(&self) {
        self.state
            .lock()
            .expect("dictation store poisoned")
            .expire((self.now)());
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .expect("dictation store poisoned")
            .sessions
            .len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn connected(&self) -> bool {
        self.state
            .lock()
            .expect("dictation store poisoned")
            .writer
            .is_some()
    }

    #[cfg(feature = "testing")]
    pub fn retained_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .sessions
            .values()
            .map(|s| s.last.len())
            .sum()
    }

    #[cfg(feature = "testing")]
    pub fn reading_bodies(&self) -> usize {
        DICTATION_MAX_ACTIVE_CAPABILITIES - self.bodies.available_permits()
    }

    pub fn shutdown(&self) {
        self.state
            .lock()
            .expect("dictation store poisoned")
            .disconnect();
    }

    pub(crate) fn install(&self) -> Option<Relay> {
        let mut state = self.state.lock().expect("dictation store poisoned");
        if state.writer.is_some() {
            return None;
        }
        let (tx, rx) = mpsc::channel(DICTATION_RELAY_CAPACITY);
        let (close, closed) = oneshot::channel();
        state.generation += 1;
        let generation = state.generation;
        state.writer = Some(Writer {
            generation,
            tx,
            close,
        });
        Some(Relay {
            rx,
            closed,
            store: self.clone(),
            generation,
        })
    }

    #[cfg(feature = "testing")]
    pub fn test_relay(&self) -> Relay {
        self.install().expect("one installed relay")
    }

    pub(crate) fn terminal(&self, generation: u64, ingress_id: &str) {
        let mut state = self.state.lock().expect("dictation store poisoned");
        if state
            .writer
            .as_ref()
            .is_none_or(|w| w.generation != generation)
        {
            return;
        }
        let token = state
            .sessions
            .iter()
            .find(|(_, s)| s.finalizing && s.ingress_id == ingress_id)
            .map(|(t, _)| t.clone());
        if let Some(token) = token {
            state.sessions.remove(&token);
        } else {
            tracing::debug!(outcome = "unknown_terminal", "dictation terminal ignored");
        }
    }

    #[cfg(feature = "testing")]
    pub fn test_terminal(&self, ingress_id: &str) {
        let generation = self.state.lock().unwrap().generation;
        self.terminal(generation, ingress_id);
    }

    /// Each HTTP handler owns its body future, outside the control reader.
    /// A non-waiting global permit also bounds simultaneous buffered bodies.
    pub async fn body(&self, token: &str, body: Body, limit: usize) -> Result<Vec<u8>, StatusCode> {
        let Ok(_permit) = self.bodies.try_acquire() else {
            self.cancel(token);
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        match tokio::time::timeout(BODY_DEADLINE, to_bytes(body, limit)).await {
            Ok(Ok(bytes)) => Ok(bytes.to_vec()),
            result => {
                self.cancel(token);
                Err(if result.is_err() {
                    StatusCode::REQUEST_TIMEOUT
                } else {
                    StatusCode::PAYLOAD_TOO_LARGE
                })
            }
        }
    }
}

impl State {
    fn disconnect(&mut self) {
        self.sessions.clear();
        if let Some(writer) = self.writer.take() {
            let _ = writer.close.send(());
        }
    }

    /// Close the duplex link on queue failure so the control plane discards
    /// every session, including one whose `Cancel` could not be queued.
    fn send(&mut self, packet: RelayPacket) -> bool {
        if self
            .writer
            .as_ref()
            .is_some_and(|w| w.tx.try_send(packet).is_ok())
        {
            true
        } else {
            self.disconnect();
            false
        }
    }

    fn cancel(&mut self, token: &str) {
        if let Some(session) = self.sessions.remove(token) {
            self.send(RelayPacket {
                header: DictationIngress::Cancel {
                    ingress_id: session.ingress_id,
                },
                body: Vec::new(),
            });
        }
    }

    fn expire(&mut self, now: Instant) {
        let expired: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| now >= s.expires)
            .map(|(t, _)| t.clone())
            .collect();
        for token in expired {
            self.cancel(&token);
        }
    }
}

/// Dropping the connection future, including daemon abort, clears its
/// sessions. Check the generation so an old guard cannot clear a newer
/// connection's sessions.
pub struct Relay {
    pub rx: mpsc::Receiver<RelayPacket>,
    pub closed: oneshot::Receiver<()>,
    pub(crate) generation: u64,
    store: DictationIngressStore,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let mut state = self.store.state.lock().expect("dictation store poisoned");
        if state
            .writer
            .as_ref()
            .is_some_and(|w| w.generation == self.generation)
        {
            state.disconnect();
        }
    }
}

fn random_id() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

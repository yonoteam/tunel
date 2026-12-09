//! Admission of phone diagnostics pieces and the one thread that stores them.
//!
//! The reader thread only calls [`Diagnostics::admit`], which never blocks: a
//! piece beyond the device's rate or beyond the writer's queue is dropped and
//! owed to the device's next stored piece. Nothing here reaches a control
//! command, so a stalled or failing disk costs diagnostics only.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use proto::frame::Frame;

use crate::diagnostics::{diagnostics_dir, Caps, DiagnosticsStore, ServerDropped, Written};

pub(crate) const WRITER_QUEUE: usize = 16;
const ADMIT_BURST: u64 = 8;
const ADMIT_PER_MINUTE: u64 = 30;
const MS_PER_PIECE: u64 = 60_000 / ADMIT_PER_MINUTE;

/// A token bucket in milliseconds of refill, so every step is exact integer
/// arithmetic.
pub struct Admission {
    credit_ms: u64,
    at: Instant,
}

impl Admission {
    const CAPACITY_MS: u64 = ADMIT_BURST * MS_PER_PIECE;

    pub fn new(now: Instant) -> Self {
        Self {
            credit_ms: Self::CAPACITY_MS,
            at: now,
        }
    }

    pub fn admit(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_millis();
        self.at = self.at.max(now);
        self.credit_ms = (self.credit_ms as u128 + elapsed).min(Self::CAPACITY_MS as u128) as u64;
        match self.credit_ms.checked_sub(MS_PER_PIECE) {
            Some(rest) => {
                self.credit_ms = rest;
                true
            }
            None => false,
        }
    }
}

struct Job {
    device: String,
    body: serde_json::Value,
    owed: ServerDropped,
}

enum Msg {
    Piece(Job),
    #[cfg(feature = "testing")]
    Flush(SyncSender<()>),
    #[cfg(feature = "testing")]
    Hold {
        entered: SyncSender<()>,
        release: Receiver<()>,
    },
}

#[derive(Default)]
struct Admitted {
    buckets: HashMap<String, Admission>,
    owed: HashMap<String, ServerDropped>,
}

pub(crate) struct Diagnostics {
    admitted: Mutex<Admitted>,
    queue: Option<SyncSender<Msg>>,
    queued: Arc<AtomicUsize>,
}

impl Diagnostics {
    pub(crate) fn start(store_dir: &Path, caps: Caps, queue: usize) -> Self {
        let store = match diagnostics_dir(store_dir) {
            None => {
                tracing::warn!("no directory for diagnostics; pieces will be dropped");
                None
            }
            Some(dir) => match DiagnosticsStore::open(&dir, caps) {
                Ok(store) => Some(store),
                Err(error) => {
                    tracing::warn!(%error, dir = %dir.display(), "diagnostics store did not open; pieces will be dropped");
                    None
                }
            },
        };
        let queued = Arc::new(AtomicUsize::new(0));
        let queue = match store {
            None => None,
            Some(store) => {
                let (tx, rx) = sync_channel(queue);
                let counter = queued.clone();
                // Detached on purpose: a stalled disk must not hold up a stop.
                // The thread ends when the queue closes.
                std::thread::Builder::new()
                    .name("diagnostics-writer".into())
                    .spawn(move || write_all(store, rx, counter))
                    .expect("spawn the diagnostics writer");
                Some(tx)
            }
        };
        Self {
            admitted: Mutex::default(),
            queue,
            queued,
        }
    }

    pub(crate) fn admit(&self, device_id: &str, frame: Frame, now: Instant) {
        let mut admitted = self.admitted.lock().unwrap_or_else(PoisonError::into_inner);
        let Admitted { buckets, owed } = &mut *admitted;
        let pending = owed.entry(device_id.to_owned()).or_default();
        let allowed = buckets
            .entry(device_id.to_owned())
            .or_insert_with(|| Admission::new(now))
            .admit(now);
        let sent = allowed
            && self.queue.as_ref().is_some_and(|queue| {
                self.queued.fetch_add(1, Ordering::SeqCst);
                let job = Job {
                    device: device_id.to_owned(),
                    body: frame.body.unwrap_or(serde_json::Value::Null),
                    owed: *pending,
                };
                match queue.try_send(Msg::Piece(job)) {
                    Ok(()) => true,
                    Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                        self.queued.fetch_sub(1, Ordering::SeqCst);
                        false
                    }
                }
            });
        if sent {
            *pending = ServerDropped::default();
        } else {
            pending.pieces = pending.pieces.saturating_add(1);
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn pending(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn flush(&self) {
        let (ack, done) = sync_channel(0);
        if let Some(queue) = &self.queue {
            if queue.send(Msg::Flush(ack)).is_ok() {
                let _ = done.recv();
            }
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold(&self) -> Held {
        let (entered, inside) = sync_channel(0);
        let (release, wait) = sync_channel(0);
        let queue = self.queue.as_ref().expect("a diagnostics writer to hold");
        queue
            .send(Msg::Hold {
                entered,
                release: wait,
            })
            .expect("the writer is running");
        inside.recv().expect("the writer took the hold");
        Held(Some(release))
    }
}

/// While alive, the writer is parked and takes no piece from its queue.
#[cfg(feature = "testing")]
pub struct Held(Option<SyncSender<()>>);

#[cfg(feature = "testing")]
impl Drop for Held {
    fn drop(&mut self) {
        self.0.take();
    }
}

fn write_all(mut store: DiagnosticsStore, rx: Receiver<Msg>, queued: Arc<AtomicUsize>) {
    let mut warned = false;
    for msg in rx {
        match msg {
            Msg::Piece(job) => {
                queued.fetch_sub(1, Ordering::SeqCst);
                let now_s = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                match store.write(&job.device, &job.body, job.owed, now_s) {
                    Written::Failed(error) if !warned => {
                        warned = true;
                        tracing::warn!(%error, "a diagnostics piece could not be stored");
                    }
                    Written::Capped if !warned => {
                        warned = true;
                        tracing::warn!("a diagnostics file is at its cap; pieces are dropped");
                    }
                    Written::Failed(_) | Written::Capped | Written::Invalid => {}
                    Written::Stored => warned = false,
                }
            }
            #[cfg(feature = "testing")]
            Msg::Flush(ack) => {
                let _ = ack.send(());
            }
            #[cfg(feature = "testing")]
            Msg::Hold { entered, release } => {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
    }
}

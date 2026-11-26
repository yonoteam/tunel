//! The per-resident lifecycle claims: one local gate per resident, and a
//! cross-process flock per resident that extends the gate to other processes.
//!
//! The gate serialises every lifecycle operation on one resident inside this
//! process: stops, resumes, handoffs, forgets, retirements, sweeps, native
//! owner outcomes, held-period imports and the grant workers. The flock
//! extends the same serialisation to one-shot `Cp::open` commands, which run
//! in another process, which no mutex in this process can serialise with.
//! When both are held, the gate is taken first, then the flock.
//!
//! A claim carries the id of the resident it holds. [`LocalClaim`] is the
//! held gate, obtained only from [`Gate::lock`] (or a [`GateSet`]).
//! [`LifecycleClaim`] is the held gate and flock, obtained only from
//! [`LocalClaim::flock`], which borrows the local claim so the gate cannot be
//! released first. A
//! function that needs a resident's lifecycle held takes the claim and reads
//! the resident's id from it, so it cannot be called without the claim, nor
//! with another resident's.

#[cfg(debug_assertions)]
use super::lock_order::{Held, Rank};
use crate::lockfile::{self, FileLock};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

#[cfg(feature = "testing")]
use super::test_hooks::ContentionSlot;

/// One local gate per resident.
pub(super) struct Lifecycle {
    /// Entries are never removed. A caller locks a gate after releasing this
    /// map, so removing an entry while a gate is held, or about to be locked,
    /// would let a second caller create a fresh gate for the same resident
    /// and run beside the first. The map therefore keeps one small entry for
    /// every resident this process has seen, which avoids a reference count.
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Read at each flock acquisition, so a test may set it at any point.
    #[cfg(feature = "testing")]
    flock_contention: ContentionSlot,
}

/// One resident's gate, not yet locked. The caller keeps it alive for as long
/// as it holds the claims borrowed from it.
pub(super) struct Gate {
    model_id: Arc<str>,
    mutex: Arc<Mutex<()>>,
    #[cfg(feature = "testing")]
    flock_contention: ContentionSlot,
}

/// A resident's held local gate. It serialises with this daemon's own
/// lifecycle work only, not with a one-shot command in another process.
pub(super) struct LocalClaim<'a> {
    gate: &'a Gate,
    #[cfg(debug_assertions)]
    _order: Held,
    _held: MutexGuard<'a, ()>,
}

/// A resident's local gate and cross-process lifecycle flock, both held. The
/// only way to obtain one is [`LocalClaim::flock`].
pub(super) struct LifecycleClaim<'a> {
    model_id: &'a str,
    _flock: FileLock,
}

/// Several residents' gates, sorted by resident id and without duplicates,
/// so every holder of more than one takes them in the same order.
pub(super) struct GateSet {
    gates: Vec<Gate>,
}

impl Lifecycle {
    pub(super) fn new(#[cfg(feature = "testing")] flock_contention: ContentionSlot) -> Self {
        Self {
            gates: Mutex::new(HashMap::new()),
            #[cfg(feature = "testing")]
            flock_contention,
        }
    }

    /// Returns the gate of `model_id`. The map is locked only for the lookup,
    /// never during an operation.
    pub(super) fn gate(&self, model_id: &str) -> Gate {
        let mutex = self
            .gates
            .lock()
            .expect("lifecycle gates")
            .entry(model_id.to_string())
            .or_default()
            .clone();
        Gate {
            model_id: Arc::from(model_id),
            mutex,
            #[cfg(feature = "testing")]
            flock_contention: Arc::clone(&self.flock_contention),
        }
    }

    /// Returns the gates of `ids`, sorted and deduplicated. A resident named
    /// twice (a sender messaging itself) gets one gate, locked once.
    pub(super) fn gates(&self, ids: &[&str]) -> GateSet {
        let mut ids = ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        GateSet {
            gates: ids.iter().map(|id| self.gate(id)).collect(),
        }
    }
}

impl Gate {
    pub(super) fn lock(&self) -> LocalClaim<'_> {
        LocalClaim {
            gate: self,
            // The order check runs before the blocking lock, so a re-lock
            // panics rather than hangs.
            #[cfg(debug_assertions)]
            _order: self.order(),
            _held: self.mutex.lock().expect("resident lifecycle gate"),
        }
    }

    #[cfg(debug_assertions)]
    fn order(&self) -> Held {
        Held::enter(Rank::Lifecycle, &*self.mutex, Some(&self.model_id))
    }
}

impl std::fmt::Debug for LocalClaim<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalClaim")
            .field("model_id", &self.model_id())
            .finish_non_exhaustive()
    }
}

impl LocalClaim<'_> {
    pub(super) fn model_id(&self) -> &str {
        &self.gate.model_id
    }

    /// Takes this resident's cross-process lifecycle flock while the gate
    /// stays held.
    ///
    /// The owner-only flock file lives under the private `store_dir/control`
    /// directory, not beside the trace channels, because a trace write can
    /// fail in exactly the situation where the daemon must still stop an
    /// owner. The file is never renamed or unlinked, and the kernel releases
    /// the lock if a command dies mid-operation. The file name is a hash of
    /// the resident id, so it is unambiguous and does not expose a workspace
    /// or session id.
    pub(super) fn flock(&self, store_dir: &Path) -> anyhow::Result<LifecycleClaim<'_>> {
        let model_id = self.model_id();
        let digest = Sha256::digest(model_id.as_bytes());
        let control = crate::native::control_dir(store_dir)?;
        let path = control.join(format!("lifecycle-{}.lock", hex::encode(digest)));
        #[cfg(feature = "testing")]
        if let Some(hook) = self
            .gate
            .flock_contention
            .lock()
            .expect("lifecycle flock contention hook")
            .clone()
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            use std::os::unix::io::AsRawFd as _;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)?;
            // The probe tries the same file that the blocking acquisition
            // below takes. The hook fires only when the kernel reports that
            // another process or thread holds that flock. A signal sent before
            // the call would not prove contention, so it cannot replace this
            // probe.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            } else {
                let error = std::io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(libc::EWOULDBLOCK)) {
                    hook(model_id);
                } else {
                    return Err(error.into());
                }
            }
        }
        Ok(LifecycleClaim {
            model_id,
            _flock: lockfile::exclusive(&path, true)?,
        })
    }
}

impl LifecycleClaim<'_> {
    pub(super) fn model_id(&self) -> &str {
        self.model_id
    }
}

impl GateSet {
    /// Locks every gate, in order, blocking on each.
    pub(super) fn lock_all(&self) -> Vec<LocalClaim<'_>> {
        self.gates.iter().map(Gate::lock).collect()
    }

    /// Locks every gate, in order, by polling, and fails at `deadline` rather
    /// than blocking past it. A resident whose gate stays busy must not
    /// consume the caller's own deadline.
    pub(super) fn try_lock_until(&self, deadline: Instant) -> anyhow::Result<Vec<LocalClaim<'_>>> {
        let mut claims = Vec::with_capacity(self.gates.len());
        for gate in &self.gates {
            // Before polling, the order is checked without the same-lock
            // rule. The claim is checked in full, and recorded, once the poll
            // acquires the gate.
            #[cfg(debug_assertions)]
            super::lock_order::before_poll(
                Rank::Lifecycle,
                super::lock_order::identity(&*gate.mutex),
                Some(&*gate.model_id),
            );
            loop {
                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "resident lifecycle gate remained busy until the message deadline"
                    );
                }
                match gate.mutex.try_lock() {
                    Ok(guard) => {
                        if Instant::now() >= deadline {
                            anyhow::bail!("message outcome deadline elapsed during gate admission");
                        }
                        claims.push(LocalClaim {
                            gate,
                            #[cfg(debug_assertions)]
                            _order: gate.order(),
                            _held: guard,
                        });
                        break;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(std::sync::TryLockError::Poisoned(_)) => panic!("resident gate poisoned"),
                }
            }
        }
        Ok(claims)
    }
}

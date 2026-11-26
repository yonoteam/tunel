//! The registry's local ordering gate, kept apart from the rest of `Cp`.
//!
//! `Registry::load_or_create` takes an OS-level file lock (`lockfile.rs`),
//! which serialises the daemon and one-shot CLIs across processes (see its
//! doc comment). `RegistryGate`'s `Mutex<()>` only serialises this process's
//! own threads before they take that file lock, so concurrent local writers
//! queue on the mutex instead of retrying the file open. Neither lock covers
//! the shim connections.

use std::path::PathBuf;
use std::sync::Mutex;

#[cfg(debug_assertions)]
use super::lock_order::{Held, Rank};
use crate::registry::Registry;

/// Reopens the locked registry for every transaction.
///
/// The type deliberately holds nothing of `Cp`, only the registry path and its
/// own ordering mutex, so it cannot reach `Cp::shims` or `Cp::approvals`. A
/// method on `Cp` could be extended to lock them without a change to its
/// signature, and this type cannot. The lock order, including the rule for
/// the `Shims` connection table, is in `lock_order.rs`. The pending-approvals
/// map (`Approvals` in `daemon/approvals.rs`) is never held across a registry
/// call.
///
/// The type does not stop a closure written inside `impl Cp` from capturing
/// `self: &Cp` and locking `self.shims` inside `self.registry.with(...)`.
/// `Cp`'s fields are all interior-mutable (`Mutex`, `AtomicU64`, ...), so
/// both are shared borrows of disjoint fields, and shared borrows never
/// conflict. **One caller does this on purpose.** `Cp::promote_if_fresh`
/// reads `self.shims` inside the transaction, because its question (is this
/// connection older than the state the transaction is about to overwrite?)
/// has a correct answer only while the registry write it is ordered with is
/// held. Reading the answer before the transaction would be a check-then-act
/// race against the lock that serialises the two. That caller takes the locks
/// in the order `lock_order.rs` gives. The guarantee is therefore narrower
/// than "no registry transaction reaches the shims": reaching them is a
/// visible act at a call site inside `impl Cp`, and a registry helper written
/// against this type cannot acquire them by accident.
pub(crate) struct RegistryGate {
    lock: Mutex<()>,
    path: PathBuf,
}

impl RegistryGate {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            lock: Mutex::new(()),
            path,
        }
    }

    /// Runs `f` in a registry transaction, waiting for the local mutex and
    /// then the file lock. The file lock, not this process's mutex,
    /// serialises the daemon with one-shot CLIs.
    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&mut Registry) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        #[cfg(debug_assertions)]
        let _order = Held::enter(Rank::Registry, &self.lock, None);
        let _guard = self.lock.lock().expect("registry lock");
        let mut registry = Registry::load_or_create(&self.path)?;
        f(&mut registry)
    }

    /// Runs `f` in a registry transaction only when neither the local mutex
    /// nor the file lock is held by another writer, and returns `Ok(None)`
    /// otherwise. The heartbeat's activity map calls it: a tick that waits
    /// behind another writer sends its heartbeat late, and on a late heartbeat
    /// the phone tells the operator the kill switch may be down. The heartbeat
    /// retries on its next tick, so declining loses nothing.
    pub(crate) fn try_with<T>(
        &self,
        f: impl FnOnce(&mut Registry) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        // A polled acquisition cannot hang, so the check before it skips the
        // same-lock rule. Once acquired, the lock is checked and recorded like
        // a blocking acquisition.
        #[cfg(debug_assertions)]
        super::lock_order::before_poll(
            Rank::Registry,
            super::lock_order::identity(&self.lock),
            None,
        );
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(None);
        };
        #[cfg(debug_assertions)]
        let _order = Held::enter(Rank::Registry, &self.lock, None);
        let Some(mut registry) = Registry::try_load_or_create(&self.path)? else {
            return Ok(None);
        };
        f(&mut registry).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Barrier};
    use std::thread;
    use std::time::Duration;

    use super::RegistryGate;

    /// A heartbeat tick must never wait behind a writer, so `try_with` must
    /// return `Ok(None)` while another transaction is in progress. The test
    /// holds `with` open on one thread and receives `try_with`'s result
    /// through a channel with a timeout, so a regression to blocking fails the
    /// assertion instead of hanging the suite.
    #[test]
    fn a_parked_transaction_makes_try_with_decline_rather_than_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("registry.json");
        let gate = Arc::new(RegistryGate::new(path));

        let barrier = Arc::new(Barrier::new(2));

        let holder_gate = Arc::clone(&gate);
        let holder_barrier = Arc::clone(&barrier);
        let holder = thread::spawn(move || {
            holder_gate
                .with(|_registry| {
                    holder_barrier.wait();
                    thread::sleep(Duration::from_secs(1));
                    Ok(())
                })
                .unwrap();
        });

        barrier.wait();

        let (tx, rx) = mpsc::channel();
        let decliner_gate = Arc::clone(&gate);
        thread::spawn(move || {
            let result = decliner_gate.try_with(|_registry| Ok(()));
            let _ = tx.send(result);
        });

        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(result) => {
                assert!(
                    matches!(result, Ok(None)),
                    "try_with should decline while `with` holds the gate, got {result:?}"
                );
            }
            Err(_) => panic!("try_with waited past its 500ms budget instead of declining"),
        }

        holder.join().unwrap();
    }

    /// Two threads running transactions through one gate are never inside a
    /// transaction at the same time. The test runs against `RegistryGate`, the
    /// type that serialises the transactions, rather than through a shared
    /// `Cp`.
    #[test]
    fn concurrent_transactions_through_one_gate_are_exclusive() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("registry.json");
        let gate = Arc::new(RegistryGate::new(path));
        let inside = Arc::new(AtomicBool::new(false));

        const ITERATIONS: usize = 25;

        let run = |gate: Arc<RegistryGate>, inside: Arc<AtomicBool>| {
            move || {
                for _ in 0..ITERATIONS {
                    gate.with(|_registry| {
                        assert!(
                            !inside.swap(true, Ordering::SeqCst),
                            "two transactions were inside the gate at once"
                        );
                        thread::sleep(Duration::from_millis(2));
                        inside.store(false, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
                }
            }
        };

        let a = thread::spawn(run(Arc::clone(&gate), Arc::clone(&inside)));
        let b = thread::spawn(run(gate, inside));

        a.join().unwrap();
        b.join().unwrap();
    }
}

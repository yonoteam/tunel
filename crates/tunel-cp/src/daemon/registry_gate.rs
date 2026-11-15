//! The registry's local ordering gate, kept apart from the rest of `Cp`.
//!
//! `Registry::load_or_create` takes an OS-level file lock (`lockfile.rs`)
//! that is what actually coordinates the daemon and one-shot CLIs across
//! processes; see its own doc comment. `RegistryGate`'s `Mutex<()>` only
//! orders this process's own threads ahead of that file lock, so concurrent
//! local writers queue instead of retrying the file open. Neither lock is
//! about the shims.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::registry::Registry;

/// Reopens the locked registry for every transaction.
///
/// Deliberately holds nothing of `Cp`: `daemon/mod.rs` documents a lock order
/// in four places — registry before shims, never the reverse, and the
/// pending-approvals map (`daemon/approvals.rs`'s `Approvals`) never held
/// across a registry call. This type cannot itself reach `Cp::shims` or
/// `Cp::approvals`, because it holds only a path and its own ordering mutex
/// — unlike the `with_registry` method this replaced, which lived on `Cp`
/// and so could have been extended to reach them without so much as
/// changing its signature.
///
/// This does not, by itself, stop a caller's closure from separately
/// capturing `self: &Cp` at a call site inside `impl Cp` and reaching the
/// shims that way. `Cp`'s fields are all interior-mutable (`Mutex`,
/// `AtomicU64`, ...), so a closure that locks `self.shims` inside
/// `self.registry.with(...)` borrow-checks fine: both are shared borrows of
/// disjoint fields, and shared borrows never conflict, no matter how many of
/// them are live at once. **One caller does exactly that**, on purpose:
/// `Cp::promote_if_fresh` reads `self.shims` inside the transaction, because
/// the question it asks — is this connection older than the state it is about
/// to overwrite? — is only answerable against the write it is ordered with,
/// and reading the answer before entering the transaction is check-then-act
/// against the very lock that orders the race. It takes the locks in the
/// documented order, registry then shims. What this type buys is therefore
/// narrower than "nobody reaches the shims", and still real: reaching them is
/// a visible act at a call site inside `impl Cp` rather than something a
/// registry helper could acquire by accident, and the type such a helper would
/// naturally be written against cannot see `Cp` at all.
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

    /// Blocking registry transaction. The file and its lock, not this
    /// process's mutex, coordinate daemon and one-shot CLIs.
    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&mut Registry) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let _guard = self.lock.lock().expect("registry lock");
        let mut registry = Registry::load_or_create(&self.path)?;
        f(&mut registry)
    }

    /// Nonblocking registry transaction, for a caller that must not wait
    /// behind another writer. The heartbeat's activity map is what needs it:
    /// a tick that queues is a heartbeat that arrives late, and a late
    /// heartbeat is the phone telling the operator the kill switch may be
    /// down. It retries on the next tick, so nothing is lost by declining.
    pub(crate) fn try_with<T>(
        &self,
        f: impl FnOnce(&mut Registry) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(None);
        };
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

    /// The heartbeat's whole guarantee is that a tick never queues behind a
    /// writer: `try_with` must answer `Ok(None)` instead of waiting while
    /// another transaction is in flight. This pins that by holding `with`
    /// open on one thread and reading `try_with`'s result through a channel
    /// with a bound, so a regression to blocking fails the assertion instead
    /// of hanging the suite.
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

    /// The missing "concurrent registry transactions through one shared `Cp`"
    /// exercise, pinned at the type that actually owns the ordering: two
    /// threads driving the same gate must never both be inside a transaction
    /// at once.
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

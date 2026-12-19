//! The daemon's lock order, written once, and checked at runtime in debug and
//! test builds.
//!
//! The global write_offer mutex, when needed, is outermost and spans only
//! lookup through publication. Its ordering is documented but unranked.
//!
//! A thread that holds more than one of these locks takes them in this order,
//! from first to last:
//!
//! 1. [`Rank::Lifecycle`]: a resident's local lifecycle gate
//!    (`lifecycle_claims.rs`). Several are held at once only for different
//!    residents taken in ascending resident-id order, which is how
//!    `Lifecycle::gates` hands them out. The cross-process lifecycle flock is
//!    taken right after its own gate and only while that gate is held, so the
//!    gate's place in the order is the flock's too. The flock is not checked
//!    separately.
//! 2. [`Rank::CoordinatorAdmission`]: the coordinator's admission gate
//!    (`messaging.rs`).
//! 3. [`Rank::NativeProjection`]: the native projection gate (`natives.rs`).
//! 4. [`Rank::MessageProjection`]: the message projection gate
//!    (`messaging.rs`).
//! 5. [`Rank::SpawnAdmission`]: spawn admission (`spawns.rs`). It is only
//!    ever held above a registry transaction and never together with ranks 2
//!    to 4, so its position relative to them is a convention, not a
//!    constraint any code path imposes.
//! 6. [`Rank::ShimWriter`]: one shim connection's writer (`shims.rs`). It is
//!    held while the send's `authorize` and `before_write` hooks run, and
//!    those hooks open registry transactions, so it sits above the registry.
//!    No path holds a registry transaction and then takes a writer.
//!    The `Shims` connection table is a different lock and is not ranked: it
//!    is read or changed only in short operations that take nothing else, so
//!    it may be read inside a registry transaction (`promote_if_fresh`), and
//!    is never held while one is entered.
//! 7. [`Rank::Registry`]: a registry transaction (`registry_gate.rs`). The
//!    registry file's own OS lock is taken inside it and is internal to it.
//! 8. [`Rank::NativeStore`]: the native store (`natives.rs`). Adopting a
//!    native child reads it inside a registry transaction. Every other use
//!    takes and releases it outside one. It is never held while a registry
//!    transaction is entered.
//!
//! Process admission is outside the order: it is a non-blocking shared flock
//! that can refuse a launch but cannot wait, so it cannot deadlock, and it is
//! taken both before and after the lifecycle claims.
//!
//! Never call the unclaimed `Cp::record_trace` while holding any ranked lock:
//! its failure path takes the resident's lifecycle gate, which ranks first.
//! Under a held claim use `record_trace_claimed`. Elsewhere use
//! `record_marker`.
//!
//! In debug and test builds each acquisition records its rank and the lock's
//! address on a thread-local list before it blocks, and removes that entry by
//! address when the guard drops (guards are not always dropped in reverse
//! order). An acquisition panics, naming both locks, when this thread already
//! holds a lock of a later rank, when it holds one of the same rank (except
//! lifecycle gates for different residents taken in ascending order), or when
//! it already holds the very same lock. Because the check comes before the
//! blocking `lock()`, a same-thread re-lock panics instead of hanging.
//! A polled acquisition (`try_lock`, once or until a deadline) skips only the
//! same-lock rule before it polls, because re-polling a lock this thread holds
//! times out rather than hangs. Once it acquires, it is checked and recorded
//! like a blocking acquisition.
//!
//! The whole module is compiled only with `debug_assertions`: a release build
//! has no list, no check and no extra field on any guard.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::{Arc, MutexGuard};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Rank {
    Lifecycle,
    CoordinatorAdmission,
    NativeProjection,
    MessageProjection,
    SpawnAdmission,
    ShimWriter,
    Registry,
    NativeStore,
}

struct Entry {
    rank: Rank,
    identity: usize,
    model_id: Option<Arc<str>>,
}

thread_local! {
    static HELD: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

/// The identity of a lock: its address, which is stable for as long as any
/// thread can hold the lock.
pub(super) fn identity<T: ?Sized>(lock: &T) -> usize {
    std::ptr::from_ref(lock).cast::<()>() as usize
}

fn describe(rank: Rank, model_id: Option<&str>) -> String {
    match model_id {
        Some(model_id) => format!("{rank:?} ({model_id})"),
        None => format!("{rank:?}"),
    }
}

/// Panics if this thread may not take the lock `identity` of `rank` now.
/// Called before the blocking acquisition.
pub(super) fn before_acquire(rank: Rank, identity: usize, model_id: Option<&str>) {
    check(rank, identity, model_id, true);
}

/// Panics if this thread may not start polling for the lock `identity` of
/// `rank`. The same lock already held is allowed here: polling for it gives up
/// instead of hanging. [`Held::enter`] checks again, in full, once the poll
/// has acquired.
pub(super) fn before_poll(rank: Rank, identity: usize, model_id: Option<&str>) {
    check(rank, identity, model_id, false);
}

fn check(rank: Rank, identity: usize, model_id: Option<&str>, blocking: bool) {
    let violation = HELD.with(|held| {
        let held = held.borrow();
        held.iter().find_map(|entry| {
            let reason = if entry.identity == identity {
                if !blocking {
                    return None;
                }
                "is already held by this thread; locking it again would never return"
            } else if entry.rank > rank {
                "was taken while holding a lock that comes after it"
            } else if entry.rank == rank {
                let sorted_lifecycle = rank == Rank::Lifecycle
                    && matches!(
                        (entry.model_id.as_deref(), model_id),
                        (Some(held_id), Some(new_id)) if new_id > held_id
                    );
                if sorted_lifecycle {
                    return None;
                }
                "was taken while holding a lock of the same rank"
            } else {
                return None;
            };
            Some(format!(
                "lock order: {} {reason}: holding {}",
                describe(rank, model_id),
                describe(entry.rank, entry.model_id.as_deref()),
            ))
        })
    });
    // The list is no longer borrowed, so the guards dropped while this panic
    // unwinds can remove their own entries.
    if let Some(message) = violation {
        panic!("{message}");
    }
}

pub(super) fn acquired(rank: Rank, identity: usize, model_id: Option<Arc<str>>) {
    HELD.with(|held| {
        held.borrow_mut().push(Entry {
            rank,
            identity,
            model_id,
        });
    });
}

/// Removes this thread's record of the lock `identity`, wherever it is in
/// the list.
pub(super) fn released(identity: usize) {
    // The list is read with `try_with` because a guard dropped while the
    // thread is being torn down finds the list already destroyed, and then
    // nothing remains to check.
    let _ = HELD.try_with(|held| {
        let mut held = held.borrow_mut();
        if let Some(index) = held.iter().rposition(|entry| entry.identity == identity) {
            held.remove(index);
        }
    });
}

/// One recorded acquisition, removed when dropped. A guard holds one beside
/// its `MutexGuard`. It has a `MutexGuard`'s auto traits (not `Send`, but
/// `Sync`), because the record lives on this thread's list, and a guard
/// carrying one must have the same `Send` and `Sync` as in a release build.
pub(super) struct Held {
    identity: usize,
    _thread: PhantomData<MutexGuard<'static, ()>>,
}

impl Held {
    /// Checks and records an acquisition of `lock`. Call it before blocking
    /// on the lock, and keep it for as long as the lock is held.
    pub(super) fn enter<T: ?Sized>(rank: Rank, lock: &T, model_id: Option<&Arc<str>>) -> Self {
        let identity = identity(lock);
        before_acquire(rank, identity, model_id.map(|id| &**id));
        acquired(rank, identity, model_id.cloned());
        Self {
            identity,
            _thread: PhantomData,
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        released(self.identity);
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{Held, Rank};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::{Arc, Mutex};

    fn id(model_id: &str) -> Arc<str> {
        Arc::from(model_id)
    }

    fn panic_text(run: impl FnOnce()) -> String {
        let payload = catch_unwind(AssertUnwindSafe(run)).expect_err("expected a panic");
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default()
    }

    #[test]
    fn ascending_ranks_pass() {
        let locks: Vec<Mutex<()>> = (0..8).map(|_| Mutex::new(())).collect();
        let ranks = [
            Rank::Lifecycle,
            Rank::CoordinatorAdmission,
            Rank::NativeProjection,
            Rank::MessageProjection,
            Rank::SpawnAdmission,
            Rank::ShimWriter,
            Rank::Registry,
            Rank::NativeStore,
        ];
        let model = id("resident-a");
        let _held: Vec<Held> = ranks
            .iter()
            .zip(&locks)
            .map(|(rank, lock)| {
                Held::enter(*rank, lock, (*rank == Rank::Lifecycle).then_some(&model))
            })
            .collect();
    }

    #[test]
    fn an_inversion_panics_naming_both() {
        let registry = Mutex::new(());
        let gate = Mutex::new(());
        let _registry = Held::enter(Rank::Registry, &registry, None);
        let text = panic_text(|| {
            let _gate = Held::enter(Rank::Lifecycle, &gate, Some(&id("resident-a")));
        });
        assert!(text.contains("Lifecycle (resident-a)"), "{text}");
        assert!(text.contains("Registry"), "{text}");
    }

    #[test]
    fn sorted_lifecycle_claims_for_two_residents_pass() {
        let a = Mutex::new(());
        let b = Mutex::new(());
        let _a = Held::enter(Rank::Lifecycle, &a, Some(&id("resident-a")));
        let _b = Held::enter(Rank::Lifecycle, &b, Some(&id("resident-b")));
        let registry = Mutex::new(());
        let _registry = Held::enter(Rank::Registry, &registry, None);
    }

    #[test]
    fn unsorted_lifecycle_claims_panic() {
        let a = Mutex::new(());
        let b = Mutex::new(());
        let _b = Held::enter(Rank::Lifecycle, &b, Some(&id("resident-b")));
        let text = panic_text(|| {
            let _a = Held::enter(Rank::Lifecycle, &a, Some(&id("resident-a")));
        });
        assert!(text.contains("Lifecycle (resident-a)"), "{text}");
        assert!(text.contains("Lifecycle (resident-b)"), "{text}");
    }

    #[test]
    fn the_same_lock_twice_panics_before_blocking() {
        let gate = Mutex::new(());
        let _order = Held::enter(Rank::Lifecycle, &gate, Some(&id("resident-a")));
        let _held = gate.lock().unwrap();
        // Were the check after the lock, this would block forever on a mutex
        // this thread already holds.
        let text = panic_text(|| {
            let _again_order = Held::enter(Rank::Lifecycle, &gate, Some(&id("resident-a")));
            let _again = gate.lock().unwrap();
        });
        assert!(text.contains("already held by this thread"), "{text}");
        assert!(text.contains("Lifecycle (resident-a)"), "{text}");
    }

    #[test]
    fn a_polled_reacquire_of_a_held_lock_is_not_a_panic() {
        let gate = Mutex::new(());
        let _order = Held::enter(Rank::Lifecycle, &gate, Some(&id("resident-a")));
        let _held = gate.lock().unwrap();
        // Polling for a lock this thread holds gives up instead of hanging,
        // so it is allowed to start, and the poll then finds it busy.
        super::before_poll(Rank::Lifecycle, super::identity(&gate), Some("resident-a"));
        assert!(gate.try_lock().is_err());
        // The rank rules still apply to a poll.
        let registry = Mutex::new(());
        let _registry = Held::enter(Rank::Registry, &registry, None);
        let other = Mutex::new(());
        let text = panic_text(|| {
            super::before_poll(Rank::Lifecycle, super::identity(&other), Some("resident-b"));
        });
        assert!(text.contains("Lifecycle (resident-b)"), "{text}");
        assert!(text.contains("Registry"), "{text}");
    }

    #[test]
    fn an_equal_rank_other_than_lifecycle_panics() {
        let first = Mutex::new(());
        let second = Mutex::new(());
        let _first = Held::enter(Rank::Registry, &first, None);
        let text = panic_text(|| {
            let _second = Held::enter(Rank::Registry, &second, None);
        });
        assert!(text.contains("same rank"), "{text}");
        assert!(text.contains("Registry"), "{text}");
    }

    #[test]
    fn two_gates_for_the_same_resident_panic() {
        let first = Mutex::new(());
        let second = Mutex::new(());
        let _first = Held::enter(Rank::Lifecycle, &first, Some(&id("resident-a")));
        let text = panic_text(|| {
            let _second = Held::enter(Rank::Lifecycle, &second, Some(&id("resident-a")));
        });
        assert!(text.contains("same rank"), "{text}");
        assert!(text.contains("Lifecycle (resident-a)"), "{text}");
    }

    #[test]
    fn out_of_order_drop_is_tracked_by_identity() {
        let registry = Mutex::new(());
        let store = Mutex::new(());
        let registry_held = Held::enter(Rank::Registry, &registry, None);
        let store_held = Held::enter(Rank::NativeStore, &store, None);
        // The earlier lock is released first. Its entry goes and the later
        // one stays, so the store still reads as held.
        drop(registry_held);
        let text = panic_text(|| {
            let _store = Held::enter(Rank::NativeStore, &store, None);
        });
        assert!(text.contains("already held by this thread"), "{text}");
        drop(store_held);
        // Nothing is left on the list: the lowest rank may be taken.
        let gate = Mutex::new(());
        let _gate = Held::enter(Rank::Lifecycle, &gate, Some(&id("resident-a")));
    }
}

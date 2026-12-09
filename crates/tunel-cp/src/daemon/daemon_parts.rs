//! State held only by the singleton daemon, and the single check of whether
//! this control plane is the daemon or a one-shot command.
//!
//! `Cp::new` claims the singleton guard and opens every durable store below.
//! `Cp::open`, the one-shot CLI handle, opens none of them, because each is an
//! exclusive file the running daemon already holds. `Cp` therefore keeps them
//! as one `Option<DaemonParts>` reached through `Cp::daemon`, and a caller
//! that gets `None` there decides what a one-shot command does instead.
//!
//! Each component keeps its store private. Its `lock` returns a guard that
//! exposes only the store operations the daemon performs, so no code outside
//! the component can reach the store itself.

use super::diagnostics::{Diagnostics, WRITER_QUEUE};
use super::grants::Grants;
use super::messaging::Messaging;
use super::natives::Natives;
use super::retirement_state::Retirement;
use super::spawns::Spawns;
use std::path::Path;
use std::sync::{LockResult, Mutex, MutexGuard, PoisonError};

/// The coordinator limits a test opens the journal and exchange with.
pub(crate) type CoordinatorLimits = (
    crate::message_journal::MessageJournalLimits,
    crate::exchange::ExchangeRegistryLimits,
);

/// What a test may change about the stores a daemon opens. The default is the
/// production configuration.
#[derive(Clone, Copy)]
pub(crate) struct DaemonTuning {
    pub(crate) coordinator_limits: Option<CoordinatorLimits>,
    pub(crate) diagnostics_queue: usize,
}

impl Default for DaemonTuning {
    fn default() -> Self {
        Self {
            coordinator_limits: None,
            diagnostics_queue: WRITER_QUEUE,
        }
    }
}

pub(super) struct DaemonParts {
    natives: Natives,
    messaging: Messaging,
    retirement: Retirement,
    spawns: Spawns,
    grants: Grants,
    diagnostics: Diagnostics,
}

impl DaemonParts {
    /// Opens every daemon-owned store under `store_dir`, in a fixed order.
    pub(super) fn open(store_dir: &Path, tuning: DaemonTuning) -> anyhow::Result<Self> {
        let DaemonTuning {
            coordinator_limits,
            diagnostics_queue,
        } = tuning;
        let spawn_store = crate::spawn::SpawnStore::open(store_dir)?;
        let grant_store = crate::grant::GrantStore::open(store_dir)?;
        let native_store = crate::native::NativeStore::open(store_dir)?;
        let exchange = if let Some((_, limits)) = coordinator_limits {
            crate::exchange::ExchangeRegistry::open_with_limits(store_dir, limits)?
        } else {
            crate::exchange::ExchangeRegistry::open(store_dir)?
        };
        let journal = if let Some((limits, _)) = coordinator_limits {
            crate::message_journal::MessageJournal::open_with_limits(store_dir, limits)?
        } else {
            crate::message_journal::MessageJournal::open(store_dir)?
        };
        let retirement_store = crate::retirement::RetirementStore::open(store_dir)?;
        Ok(Self {
            natives: Natives::new(native_store),
            messaging: Messaging::new(exchange, journal),
            retirement: Retirement::new(retirement_store),
            spawns: Spawns::new(spawn_store),
            grants: Grants::new(grant_store),
            diagnostics: Diagnostics::start(
                store_dir,
                crate::diagnostics::Caps::SHIPPED,
                diagnostics_queue,
            ),
        })
    }

    pub(super) fn natives(&self) -> &Natives {
        &self.natives
    }

    pub(super) fn messaging(&self) -> &Messaging {
        &self.messaging
    }

    pub(super) fn retirement(&self) -> &Retirement {
        &self.retirement
    }

    pub(super) fn spawns(&self) -> &Spawns {
        &self.spawns
    }

    pub(super) fn grants(&self) -> &Grants {
        &self.grants
    }

    pub(super) fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }
}

/// The error returned when a one-shot command, which holds none of the
/// daemon's stores, reaches a daemon-only operation. Its text is the calling
/// site's existing refusal wording.
#[derive(Debug, Clone, Copy)]
pub(super) struct NotInOneShot {
    what: &'static str,
}

impl NotInOneShot {
    pub(super) const fn new() -> Self {
        Self {
            what: "this needs the running control-plane daemon",
        }
    }

    pub(super) fn saying(self, what: &'static str) -> Self {
        Self { what }
    }
}

impl std::fmt::Display for NotInOneShot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.what)
    }
}

impl std::error::Error for NotInOneShot {}

/// The result keeps the standard library's
/// poison type, so callers use `expect`, `ok` or `map_err` on it unchanged.
pub(super) fn lock_as<'a, S, G>(
    store: &'a Mutex<S>,
    wrap: impl FnOnce(MutexGuard<'a, S>) -> G,
) -> LockResult<G> {
    match store.lock() {
        Ok(guard) => Ok(wrap(guard)),
        Err(poisoned) => Err(PoisonError::new(wrap(poisoned.into_inner()))),
    }
}

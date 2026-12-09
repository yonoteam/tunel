//! The usage-limit check and the launch picker's offers: the configuration of
//! each, the requests waiting on each, and the clock the usage check reads.
//!
//! The `usage` and `launch_models` fields are behind locks only because a test
//! replaces them after the control plane is shared
//! (`testing::configure_usage_probe`, `testing::configure_launch_models`).
//! Production code never writes either after construction.

use crate::launch_models::LaunchModels;
use crate::usage::UsageProbeConfig;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// The requests waiting on a single-flight check (the usage limits, or the
/// launch offer of a row that starts a harness), and whether that check is
/// running. At most one check of each kind runs at a time.
pub(crate) struct Waiters<A> {
    pub(crate) running: bool,
    pub(crate) asks: Vec<A>,
}

impl<A> Default for Waiters<A> {
    fn default() -> Self {
        Self {
            running: false,
            asks: Vec::new(),
        }
    }
}

/// Runs its closure when dropped during a panic: how a single-flight check's
/// thread clears `Waiters::running` if it dies.
pub(super) struct OnPanic<F: FnMut()>(pub(super) F);

impl<F: FnMut()> Drop for OnPanic<F> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            (self.0)();
        }
    }
}

pub(crate) struct UsageState {
    /// The harness binaries, the dedicated empty directory they run in, and
    /// the shared single-flight cache used by the usage check.
    usage: Mutex<UsageProbeConfig>,
    /// See `commands::ask_usage`.
    usage_waiters: Mutex<Waiters<String>>,
    /// The usage check's clock: the wall clock read once at start, advanced
    /// by a monotonic `Instant` since. A deadline measured on the wall clock
    /// moves when the clock is stepped, and a backward step would extend the
    /// wait on a harness that does not answer by the size of the step. This
    /// clock never goes backwards.
    usage_epoch: (Instant, i64),
    /// What each launch-picker row offers, the offer each row last answered,
    /// and the recent models.
    launch_models: Mutex<Arc<LaunchModels>>,
    /// The `(device, nonce)` requests waiting on the launch offer of each row
    /// that starts a harness to answer (Claude Code and Codex), keyed by the
    /// row's key. See `launch_models::ask`.
    launch_models_waiters: Mutex<HashMap<String, Waiters<(String, String)>>>,
}

impl UsageState {
    pub(super) fn new(
        usage: UsageProbeConfig,
        launch_models: Arc<LaunchModels>,
        wall_at_start: i64,
    ) -> Self {
        Self {
            usage: Mutex::new(usage),
            usage_waiters: Mutex::new(Waiters::default()),
            usage_epoch: (Instant::now(), wall_at_start),
            launch_models: Mutex::new(launch_models),
            launch_models_waiters: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn probe_config(&self) -> UsageProbeConfig {
        self.usage.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn configure_probe(&self, f: impl FnOnce(&mut UsageProbeConfig)) {
        f(&mut self.usage.lock().expect("usage config"));
    }

    pub(crate) fn usage_waiters(&self) -> MutexGuard<'_, Waiters<String>> {
        self.usage_waiters.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn launch_models_waiters(
        &self,
    ) -> MutexGuard<'_, HashMap<String, Waiters<(String, String)>>> {
        self.launch_models_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn launch_models(&self) -> Arc<LaunchModels> {
        self.launch_models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[cfg(feature = "testing")]
    pub(super) fn rebuild_launch_models(
        &self,
        store_dir: &std::path::Path,
        ollama: crate::launch_models::OllamaSource,
    ) {
        let probe = self.usage.lock().expect("usage config").clone();
        let rebuilt = LaunchModels::new(probe, store_dir, ollama);
        *self.launch_models.lock().expect("launch models") = Arc::new(rebuilt);
    }

    /// Unix milliseconds, monotonic: the wall-clock reading taken when this
    /// control plane started, advanced by the elapsed monotonic time. A stamp
    /// differs from the wall clock by however far the wall clock has been
    /// stepped since start. Stamps are used to compute a reading's age, not
    /// the time of day.
    pub(super) fn monotonic_now(&self) -> i64 {
        let (start, wall_at_start) = self.usage_epoch;
        let since = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
        wall_at_start.saturating_add(since)
    }
}

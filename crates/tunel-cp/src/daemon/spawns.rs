//! Durable spawn operations: the independent residents an MCP request asked
//! for, from queued to finished, with their notices and refusal events, and
//! the in-memory state that admits and schedules them. Only the singleton
//! daemon opens the store (see `daemon_parts.rs`).

use super::daemon_parts::lock_as;
#[cfg(debug_assertions)]
use super::lock_order::{Held, Rank};
use crate::spawn::{BoundRefusalEvent, BoundRefusalKey, SpawnRequest, SpawnState, SpawnStore};
use std::collections::{HashSet, VecDeque};
#[cfg(feature = "testing")]
use std::sync::Arc;
use std::sync::{LockResult, Mutex, MutexGuard, OnceLock};

pub(super) struct Spawns {
    store: Mutex<SpawnStore>,
    /// Serialises admission, which writes the spawn operation and the registry
    /// reservation in two files, within this daemon. The singleton guard
    /// prevents a second production daemon from writing either file.
    admission: Mutex<()>,
    runtime: Mutex<SpawnRuntime>,
    /// Whether the installed Claude Code supports the MCP relay a child
    /// launch needs. It is probed once per daemon process.
    claude_mcp_compatible: OnceLock<bool>,
}

/// A guard over the locked spawn store. It exposes only the operations the
/// daemon performs on spawn operations.
pub(super) struct SpawnsLocked<'a>(MutexGuard<'a, SpawnStore>);

/// The held spawn admission gate. The only way to obtain one is [`Spawns::admit`], and
/// the functions that admit an operation (request, reservation, recovery of a
/// reservation) take it as a parameter, so none can run without it.
pub(super) struct SpawnAdmissionGuard<'a> {
    spawns: &'a Spawns,
    #[cfg(debug_assertions)]
    _order: Held,
    _held: MutexGuard<'a, ()>,
}

/// The bounded worker queue: the scheduled operations, the parents that have
/// a running worker, and the number of running workers.
#[derive(Default)]
struct SpawnRuntime {
    queue: VecDeque<(String, String)>,
    scheduled: HashSet<String>,
    active_parents: HashSet<String>,
    active_workers: usize,
    paused: bool,
    #[cfg(feature = "testing")]
    after_reservation_gate: Option<Arc<ReservationGate>>,
}

#[cfg(feature = "testing")]
struct ReservationGate {
    entered: std::sync::mpsc::SyncSender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Spawns {
    pub(super) fn new(store: SpawnStore) -> Self {
        Self {
            store: Mutex::new(store),
            admission: Mutex::new(()),
            runtime: Mutex::new(SpawnRuntime::default()),
            claude_mcp_compatible: OnceLock::new(),
        }
    }

    pub(super) fn lock(&self) -> LockResult<SpawnsLocked<'_>> {
        lock_as(&self.store, SpawnsLocked)
    }

    pub(super) fn admit(&self) -> SpawnAdmissionGuard<'_> {
        SpawnAdmissionGuard {
            spawns: self,
            #[cfg(debug_assertions)]
            _order: Held::enter(Rank::SpawnAdmission, &self.admission, None),
            _held: self.admission.lock().expect("spawn admission"),
        }
    }

    /// Returns the cached probe result, running `probe` on the first call.
    pub(super) fn claude_mcp_compatible(&self, probe: impl FnOnce() -> bool) -> bool {
        *self.claude_mcp_compatible.get_or_init(probe)
    }

    fn runtime(&self) -> MutexGuard<'_, SpawnRuntime> {
        self.runtime.lock().expect("spawn runtime")
    }

    /// Queues an operation unless it is already scheduled. A scheduled
    /// operation stays scheduled until its worker finishes.
    pub(super) fn enqueue(&self, operation_id: String, parent_id: String) {
        let mut runtime = self.runtime();
        if runtime.scheduled.insert(operation_id.clone()) {
            runtime.queue.push_back((operation_id, parent_id));
        }
    }

    /// Removes the first queued operation whose parent has no running worker
    /// and counts a worker for it. Returns `None` when scheduling is paused,
    /// the worker limit is reached, or every queued parent already has a
    /// worker. At most one worker runs per parent.
    pub(super) fn start_next(&self) -> Option<(String, String)> {
        let mut runtime = self.runtime();
        if runtime.paused || super::resident_ops::spawn_worker_limit_reached(runtime.active_workers)
        {
            None
        } else if let Some(index) = runtime
            .queue
            .iter()
            .position(|(_, parent)| !runtime.active_parents.contains(parent))
        {
            let (operation_id, parent_id) = runtime.queue.remove(index).unwrap();
            runtime.active_workers += 1;
            runtime.active_parents.insert(parent_id.clone());
            Some((operation_id, parent_id))
        } else {
            None
        }
    }

    /// Releases the worker count and parent slot of a finished worker and
    /// unschedules its operation.
    pub(super) fn worker_finished(&self, operation_id: &str, parent_id: &str) {
        let mut runtime = self.runtime();
        runtime.active_workers = runtime.active_workers.saturating_sub(1);
        runtime.active_parents.remove(parent_id);
        runtime.scheduled.remove(operation_id);
    }

    /// Releases the worker count and parent slot of a worker that did not
    /// start, and puts its operation back at the front of the queue. The
    /// operation stays scheduled.
    pub(super) fn worker_not_started(&self, operation_id: String, parent_id: String) {
        let mut runtime = self.runtime();
        runtime.active_workers = runtime.active_workers.saturating_sub(1);
        runtime.active_parents.remove(&parent_id);
        runtime.queue.push_front((operation_id, parent_id));
    }

    #[cfg(feature = "testing")]
    pub(super) fn set_paused(&self, paused: bool) {
        self.runtime().paused = paused;
    }

    #[cfg(feature = "testing")]
    pub(super) fn idle(&self) -> bool {
        let runtime = self.runtime();
        runtime.active_workers == 0 && runtime.queue.is_empty()
    }

    #[cfg(feature = "testing")]
    pub(super) fn gate_next_after_reservation(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (entered, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        self.runtime().after_reservation_gate = Some(Arc::new(ReservationGate {
            entered,
            release: std::sync::Mutex::new(release_rx),
        }));
        (entered_rx, release_tx)
    }

    #[cfg(feature = "testing")]
    pub(super) fn wait_after_reservation(&self) {
        let gate = self.runtime().after_reservation_gate.take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.lock().expect("reservation gate").recv();
        }
    }
}

impl<'a> SpawnAdmissionGuard<'a> {
    pub(super) fn spawns(&self) -> &'a Spawns {
        self.spawns
    }
}

impl SpawnsLocked<'_> {
    pub(super) fn get(&self, operation_id: &str) -> Option<SpawnRequest> {
        self.0.get(operation_id)
    }

    pub(super) fn all(&self) -> Vec<SpawnRequest> {
        self.0.all()
    }

    pub(super) fn insert_or_get(&mut self, request: SpawnRequest) -> anyhow::Result<SpawnRequest> {
        self.0.insert_or_get(request)
    }

    pub(super) fn compare_and_set_state(
        &mut self,
        operation_id: &str,
        expected: &SpawnState,
        next_state: SpawnState,
    ) -> anyhow::Result<bool> {
        self.0
            .compare_and_set_state(operation_id, expected, next_state)
    }

    pub(super) fn finish_with_cleanup(
        &mut self,
        operation_id: &str,
        expected: &SpawnState,
        next_state: SpawnState,
        child_id: &str,
    ) -> anyhow::Result<bool> {
        self.0
            .finish_with_cleanup(operation_id, expected, next_state, child_id)
    }

    pub(super) fn acknowledge_child_cleanup(
        &mut self,
        operation_id: &str,
        child_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.acknowledge_child_cleanup(operation_id, child_id)
    }

    pub(super) fn acknowledge_terminal_trace_projection(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.acknowledge_terminal_trace_projection(operation_id)
    }

    pub(super) fn claim_terminal_trace_projection(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.claim_terminal_trace_projection(operation_id)
    }

    pub(super) fn release_terminal_trace_projection(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.release_terminal_trace_projection(operation_id)
    }

    pub(super) fn pending_outcome_notices(&self, parent_id: &str) -> Vec<SpawnRequest> {
        self.0.pending_outcome_notices(parent_id)
    }

    pub(super) fn begin_outcome_notice_dispatch(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.begin_outcome_notice_dispatch(operation_id)
    }

    pub(super) fn release_outcome_notice(&mut self, operation_id: &str) -> anyhow::Result<bool> {
        self.0.release_outcome_notice(operation_id)
    }

    pub(super) fn acknowledge_outcome_notice(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.acknowledge_outcome_notice(operation_id)
    }

    pub(super) fn record_bound_refusal(
        &mut self,
        key: BoundRefusalKey,
        occurred_at_ms: u64,
    ) -> anyhow::Result<Vec<BoundRefusalEvent>> {
        self.0.record_bound_refusal(key, occurred_at_ms)
    }

    pub(super) fn pending_bound_refusal_events(&self) -> Vec<BoundRefusalEvent> {
        self.0.pending_bound_refusal_events()
    }

    pub(super) fn claim_bound_refusal_event(&mut self, event_id: &str) -> anyhow::Result<bool> {
        self.0.claim_bound_refusal_event(event_id)
    }

    pub(super) fn release_bound_refusal_event(&mut self, event_id: &str) -> anyhow::Result<bool> {
        self.0.release_bound_refusal_event(event_id)
    }

    pub(super) fn acknowledge_bound_refusal_event(
        &mut self,
        event_id: &str,
    ) -> anyhow::Result<bool> {
        self.0.acknowledge_bound_refusal_event(event_id)
    }

    #[cfg(feature = "testing")]
    pub(super) fn fail_next_terminal_projection_ack_for_test(&mut self) {
        self.0.fail_next_terminal_projection_ack_for_test();
    }

    #[cfg(feature = "testing")]
    pub(super) fn fail_next_bound_refusal_ack_for_test(&mut self) {
        self.0.fail_next_bound_refusal_ack_for_test();
    }
}

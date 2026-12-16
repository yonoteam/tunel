//! The supported way to construct and drive a control plane in a test.
//!
//! Tests reach `Cp` through these functions rather than through methods on
//! `Cp` itself, so a change to `Cp`'s private layout is absorbed here instead
//! of breaking every test at once. Everything here is a test affordance, not
//! production API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proto::link::{CpToTun, TunToCp};

use crate::adapter::CpToShim;
use crate::approval::{ApprovalRequest, Decision};
use crate::daemon::disk_guard::{DiskInputs, FsProbe, FsStats, ProcMounts, SystemProbe};
use crate::daemon::{Answered, Cp, CpConfig, Listing, Resolution};
use crate::exchange::{CoordinatorPrincipal, ReplyPrincipal};
use crate::launcher::{ChildLauncher, ResidentLauncher};

/// Deterministic failures at the native cancellation durability/write
/// boundaries. These variants are test-only and never enter daemon binaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelNativeTestFault {
    RegistryProjection,
    AfterWriteEntered,
    PartialWrite,
    CancelledImmediately,
}

/// Runs native cancellation with one failure injected at its actual durable
/// preparation or socket-write boundary.
pub fn cancel_native_with_fault(
    cp: &Cp,
    model_id: &str,
    generation: u64,
    nonce: &str,
    fault: CancelNativeTestFault,
) -> anyhow::Result<&'static str> {
    cp.cancel_native_with_fault_for_test(model_id, generation, nonce, fault)
}

/// Runs native cancellation with `during_write` called inside its socket
/// write, so a test can hold one owner's write open while another owner's
/// native events are handled.
pub fn cancel_native_with_write_held(
    cp: &Cp,
    model_id: &str,
    generation: u64,
    nonce: &str,
    during_write: impl FnOnce(),
) -> anyhow::Result<&'static str> {
    cp.cancel_native_with_write_held_for_test(model_id, generation, nonce, during_write)
}

/// Constructs a coordinator principal only for tests that need to exercise the
/// exchange registry's authenticated-registry boundary.
pub fn coordinator_principal_for_test(
    model_id: &str,
    coordinator_capability: bool,
) -> anyhow::Result<CoordinatorPrincipal> {
    CoordinatorPrincipal::for_test(model_id, coordinator_capability)
}

/// Production code obtains this identity from its registered authenticated shim.
pub fn independent_reply_principal_for_test(model_id: &str) -> anyhow::Result<ReplyPrincipal> {
    ReplyPrincipal::from_authenticated_independent_shim(model_id)
}

/// The imported vocabulary's own types, reachable from an integration test.
///
/// `daemon::transcript` is crate-private and stays that way: nothing outside
/// this feature gains a path to it. The conformance generator
/// (`tests/vectors.rs`) is a separate crate and must build these values and
/// serialize them to produce vectors *from the types* rather than from a
/// third hand-written copy of the same shapes, a copy that could disagree with
/// the types. Re-exported here, beside the other affordances, rather than made
/// production API: these are the phone's vocabulary, written by
/// `daemon/held_import.rs` and read by no Rust code.
///
/// `RecordKind` is renamed on export. `lifecycle::RecordKind`, the `tunel`
/// word, is a different type declaring a different word, and a generator that
/// covers both would otherwise import two types with the same name.
pub use crate::daemon::transcript::{
    Boundary, ImportedBoundary, ImportedItem, ImportedRecord, Origin, RecordKind as ImportedKind,
    Role, Source, UnreadableCause,
};

/// A control plane and the temporary directory its state lives in, kept
/// together so the directory outlives the daemon that writes into it.
pub struct TestCp {
    pub cp: Arc<Cp>,
    pub dir: tempfile::TempDir,
    /// The config this was built from. Paths are test *inputs*, so a test
    /// reads them here rather than asking `Cp` to expose its own layout.
    pub cfg: CpConfig,
    /// Installed by `collect_link`.
    link: Mutex<Option<CollectedLink>>,
}

impl TestCp {
    pub fn config(&self) -> CpConfig {
        self.cfg.clone()
    }
}

/// Every request still held, as `(model_id, request_id)`, read through the
/// disk mirror `save_pending` writes rather than the in-memory map — because a
/// control-plane restart rebuilds the pending set from this file, not from the
/// map, so asserting through it exercises what a restart actually depends on.
///
/// A free function taking the registry path, not a `TestCp` method: the mirror
/// is written only by a control plane that holds the singleton
/// (`save_pending_checked` refuses without `Cp::daemon`), and `TestCp` is
/// built through `Cp::open`, which claims it for none of its callers. A caller
/// that wants this needs a `Cp::new`-backed control plane instead — see
/// `tests/approval.rs`'s `daemon_cp` — and can still reach the same file this
/// reads by passing its own `registry_path`.
pub fn pending_on_disk(registry_path: &Path) -> Vec<(String, String)> {
    let path = crate::pending::path_beside(registry_path);
    let store =
        crate::pending::PendingStore::load_or_create(&path).expect("read the pending mirror");
    let mut pairs: Vec<(String, String)> = store
        .records()
        .iter()
        .map(|r| (r.model_id.clone(), r.request_id.clone()))
        .collect();
    pairs.sort();
    pairs
}

/// Delivers one inbound message as if it had just arrived over the link.
///
/// Free-standing, like [`collect`] and [`pending_on_disk`], for a test that
/// drives a bare `Arc<Cp>` it built itself — through `Cp::new`, for the real
/// persistence or adapter socket `CpBuilder::open` does not give — rather than
/// a `TestCp`. See [`TestCp::deliver`] for the wrapped form.
pub fn deliver(cp: &Arc<Cp>, msg: TunToCp) -> anyhow::Result<()> {
    cp.deliver_inbound(msg)
}

/// Delivers one frame through the inbound boundary and waits for every worker
/// it spawned, so assertions cannot race the operation they are checking.
pub fn deliver_and_settle(cp: &Arc<Cp>, device_id: &str, frame: proto::frame::Frame) {
    deliver(
        cp,
        TunToCp::Inbound {
            device_id: device_id.to_string(),
            frame,
        },
    )
    .expect("the frame is handled");
    assert!(
        wait_for_inbound_workers(cp),
        "an inbound worker was still running ten seconds after the frame was delivered"
    );
}

pub fn next_to_shim(stream: &UnixStream) -> CpToShim {
    let mut reader = BufReader::new(stream.try_clone().expect("clone the shim stream"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("read from the shim end");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("not a CpToShim: {line:?} ({e})"))
}

pub fn scratch_dir(prefix: &str) -> tempfile::TempDir {
    let root = Path::new("../../tmp/t/multi-resident-workspaces");
    std::fs::create_dir_all(root).unwrap();
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(root)
        .unwrap()
}

/// One pass of the app supervisor's disconnect check, as the reconcile
/// thread runs it on each wake.
pub fn tick_apps(cp: &Cp) {
    cp.apps.tick();
}

/// Injects the same global refusal a failed setup or startup rollout produces.
pub fn refuse_resident_safety(cp: &Cp) {
    cp.refuse_resident_safety_for_test();
}

pub fn set_disk_admission(cp: &Cp, decision: crate::resident_slice::DiskDecision) {
    cp.set_disk_admission_for_test(decision);
}

pub fn resident_safety(cp: &Cp) -> Arc<crate::resident_slice::ResidentSafety> {
    cp.resident_safety_for_test()
}

pub fn refuse_disk_proof_writes(cp: &Cp, refuse: bool) {
    resident_safety(cp).refuse_disk_proof_writes(refuse);
}

pub fn try_set_disk_admission(
    cp: &Cp,
    decision: crate::resident_slice::DiskDecision,
) -> anyhow::Result<()> {
    resident_safety(cp).publish_disk(decision)
}

/// Keeps unrelated daemon-loop tests independent of the host's free space.
/// Paths, permissions and mounts remain real; only capacity is controlled.
/// Disk-policy tests may replace these inputs before starting their loops.
pub fn use_healthy_disk(cp: &Cp) {
    cp.test_hooks.set_disk_inputs(DiskInputs {
        probe: Arc::new(HealthyDiskProbe),
        mounts: Arc::new(ProcMounts),
    });
}

struct HealthyDiskProbe;

impl FsProbe for HealthyDiskProbe {
    fn existing_ancestor(&self, path: &Path) -> std::io::Result<PathBuf> {
        SystemProbe.existing_ancestor(path)
    }

    fn authority_root(&self, path: &Path) -> std::io::Result<Option<PathBuf>> {
        SystemProbe.authority_root(path)
    }

    fn stats(&self, _path: &Path) -> std::io::Result<FsStats> {
        Ok(FsStats {
            blocks: 100 * 1024 * 1024 * 1024 / 4096,
            available: 90 * 1024 * 1024 * 1024 / 4096,
            free: 90 * 1024 * 1024 * 1024 / 4096,
            block_size: 4096,
        })
    }

    fn writable(&self, path: &Path) -> bool {
        SystemProbe.writable(path)
    }
}

pub fn apply_disk_state(cp: &Cp, state: &crate::daemon::disk_guard::DiskState) {
    cp.apply_disk_policy(state);
}

/// Installs a hook that runs after successful resource admission and before
/// any lifecycle state changes.
pub fn on_resource_admission(cp: &Cp, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    cp.test_hooks.set_resource_admission(hook);
}

/// Runs `hook` at the start of every app open, on the open's worker, before
/// anything is checked: a test holds an open there with a barrier.
pub fn before_app_open(cp: &Cp, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    cp.apps.set_before_open(hook);
}

/// Delivers a shim message through its currently registered connection epoch.
pub fn deliver_registered_shim_message(
    cp: &Arc<Cp>,
    msg: crate::adapter::ShimToCp,
) -> anyhow::Result<()> {
    cp.deliver_registered_shim_message(msg)
}

/// Delivers through the shim handler with an explicitly captured epoch, so a
/// test can replace the connection and prove that a message carrying the
/// replaced connection's epoch is not routed.
pub fn deliver_shim_message_at_epoch(
    cp: &Arc<Cp>,
    msg: crate::adapter::ShimToCp,
    epoch: u64,
) -> anyhow::Result<()> {
    cp.deliver_shim_message_at_epoch_for_test(msg, epoch)
}

pub fn shim_epoch(cp: &Cp, model_id: &str) -> Option<u64> {
    cp.shim_epoch_for_test(model_id)
}

/// Submits an injected observation through the production disk-notice sender.
pub fn deliver_disk_notices(
    cp: &Cp,
    state: &crate::daemon::disk_guard::DiskState,
    affected: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    cp.deliver_disk_notices_for_test(state, affected);
}

pub fn seed_grant_operation(
    cp: &Cp,
    operation: crate::grant::GrantOperation,
) -> anyhow::Result<()> {
    cp.seed_grant_operation_for_test(operation)
}

pub fn grant_operation(cp: &Cp, operation_id: &str) -> Option<crate::grant::GrantOperation> {
    cp.grant_operation_for_test(operation_id)
}

/// Moves a grant from `from` to `to` in the daemon's own store, as another
/// writer would, for a test that needs the phase to change under a worker.
pub fn move_grant_phase(
    cp: &Cp,
    operation_id: &str,
    from: crate::grant::GrantPhase,
    to: crate::grant::GrantPhase,
    evidence: crate::grant::GrantTransitionEvidence,
) -> anyhow::Result<()> {
    cp.move_grant_phase_for_test(operation_id, from, to, evidence)
}

pub fn run_write_grant(cp: &Cp, operation_id: &str) {
    cp.run_write_grant_for_test(operation_id);
}

pub fn run_grant_rollback(cp: &Cp, operation_id: &str) {
    cp.run_grant_rollback_for_test(operation_id);
}

pub struct HeldWorkerSlots {
    _slots: Vec<crate::daemon::WorkerSlot>,
}

pub fn hold_all_worker_slots(cp: &Cp) -> HeldWorkerSlots {
    let slots = (0..crate::daemon::MAX_INBOUND_WORKERS)
        .map(|_| cp.take_worker_slot().expect("test control plane is idle"))
        .collect();
    HeldWorkerSlots { _slots: slots }
}

pub fn grant_worker_claim_count(cp: &Cp) -> usize {
    cp.grant_worker_claim_count_for_test()
}

pub fn recover_write_grants(cp: &Arc<Cp>) {
    cp.install_self_ref_for_test();
    cp.recover_write_grants_for_test();
}

pub fn retry_write_grant_work(cp: &Arc<Cp>) {
    cp.retry_write_grant_work();
}

pub fn set_grant_gate_hook(cp: &Cp, hook: Arc<dyn Fn(&'static str) + Send + Sync>) {
    cp.test_hooks.set_grant_gate(hook);
}

pub fn on_lifecycle_flock_contention(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_lifecycle_flock_contention(hook);
}

pub fn after_hard_stop_launcher_confirmed(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_hard_stop_after_launcher_confirmed(hook);
}

pub fn after_hard_stop_intent_persisted(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_hard_stop_after_intent_persisted(hook);
}

pub fn after_owner_intent_recovery(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_owner_intent_recovery(hook);
}

pub fn after_lost_resident_probe(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_lost_resident_after_probe(hook);
}

/// Runs after the complete shim-EOF lifecycle decision, including all early
/// returns. Tests use this to await the real daemon handler without relying on
/// an absence-at-timeout assertion.
pub fn after_lost_resident_complete(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_lost_resident_complete(hook);
}

/// Runs `hook` once, on the reconciliation thread, right after a pass's final
/// drain of owed marks and before the pass ends, so a test can write the
/// registry from another process at that point.
pub fn after_reconcile_final_drain(cp: &Cp, hook: Arc<dyn Fn() + Send + Sync>) {
    cp.test_hooks.set_reconcile_after_final_drain(hook);
}

pub fn after_finished_children_snapshot(cp: &Cp, hook: Arc<dyn Fn() + Send + Sync>) {
    cp.test_hooks.set_finished_children_after_snapshot(hook);
}

/// Runs `hook` inside every save's critical section: with the write lock
/// held, after the hash check passed and before anything is written. The
/// hook is process-wide, because the write lock is, and `None` removes it.
pub fn after_write_check(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    crate::write::set_after_check_hook(hook);
}

/// The annotated, unfiltered row snapshot the real finished-child answer
/// reads. Integration tests use it only as input to the real listing builder;
/// activity-map assertions keep going through `Registry::models_body`.
pub fn finished_children_rows(
    registry: &crate::registry::Registry,
) -> Vec<proto::payload::ModelRow> {
    registry.finished_children_rows()
}

pub fn reset_registry_save_count(path: &std::path::Path) {
    crate::registry::reset_save_count(path);
}

pub fn registry_save_count(path: &std::path::Path) -> usize {
    crate::registry::save_count(path)
}

pub fn fail_cancel_settlement_after_append(cp: &Cp) {
    cp.test_hooks.fail_cancel_settlement_after_append();
}

pub fn mark_native_terminal(
    cp: &Cp,
    model_id: &str,
    state: proto::payload::NativeState,
) -> anyhow::Result<()> {
    cp.mark_native_terminal_for_test(model_id, state)
}

pub fn install_self_ref(cp: &Arc<Cp>) {
    cp.install_self_ref_for_test();
}

pub fn resident_record(
    cp: &Cp,
    model_id: &str,
) -> anyhow::Result<Option<crate::registry::ResidentRecord>> {
    cp.resident_record_for_test(model_id)
}

pub fn operation_status(
    cp: &Cp,
    owner_id: &str,
    operation_id: &str,
) -> crate::adapter::McpResponse {
    cp.operation_status_for_test(owner_id, operation_id)
}

pub fn operation_status_at(
    cp: &Cp,
    owner_id: &str,
    operation_id: &str,
    now_ms: u64,
) -> crate::adapter::McpResponse {
    cp.operation_status_at_for_test(owner_id, operation_id, now_ms)
}

/// Runs the tunnel dial loop on the calling thread, standing in for
/// `tunneld`'s side of the link. Blocks until the control plane stops, so a
/// caller spawns this on its own thread. See [`TestCp::run_link`].
pub fn run_link(cp: &Arc<Cp>) {
    crate::daemon::link::run_link(cp);
}

pub use crate::daemon::dictation::Vocabulary;

pub use crate::daemon::diagnostics::{Admission as DiagnosticsAdmission, Held};

/// Parks the diagnostics writer until the returned guard is dropped.
pub fn hold_diagnostics_writer(cp: &Cp) -> Held {
    cp.diagnostics_for_test().hold()
}

/// Pieces admitted and not yet taken by the writer.
pub fn diagnostics_pending(cp: &Cp) -> usize {
    cp.diagnostics_for_test().pending()
}

/// Returns once the writer has stored everything admitted before the call.
pub fn flush_diagnostics(cp: &Cp) {
    cp.diagnostics_for_test().flush()
}

pub fn run_dictation(cp: &Arc<Cp>) {
    crate::daemon::dictation::dial_loop(cp);
}

pub fn advance_dictation_clock(cp: &Cp, by_ms: u64) {
    cp.dictation.clock_offset.fetch_add(by_ms, Ordering::SeqCst);
}

pub fn before_dictation_direct(cp: &Cp, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *cp.dictation
        .before_direct
        .lock()
        .expect("dictation direct hook") = hook;
}

pub fn dictation_writes_in_progress(cp: &Cp) -> usize {
    cp.dictation.writing.load(Ordering::SeqCst)
}

pub fn enqueue_dictation(queue: &mut std::collections::VecDeque<CpToTun>, msg: CpToTun) -> bool {
    crate::daemon::outbox::Outbox::enqueue_dictation_for_test(queue, msg)
}

/// Queues `msg` in the real outbox before its collector starts dialing. A test
/// fills the queue this way to check how a terminal dictation result is
/// dropped under real queue pressure, without a store write.
pub fn queue_dictation_fixture(cp: &Cp, msg: CpToTun) {
    cp.outbox.queue(msg);
}

/// Runs the adapter accept loop on the calling thread, so a resident's shim
/// can connect to a real adapter socket. Blocks until the control plane stops, so
/// a caller spawns this on its own thread. Does nothing useful on a control
/// plane opened through `Cp::open`, which binds no adapter socket. See
/// [`TestCp::serve_adapter`].
pub fn serve_adapter(cp: Arc<Cp>) -> anyhow::Result<()> {
    cp.serve_adapter()
}

/// Waits up to `proto::testing::WAIT` for every inbound worker spawned so far
/// to finish. On a timeout it prints the daemon's state and returns `false`.
/// A test calls it after handing the control plane a message directly.
/// Without it, an assertion can run before the worker the message spawned has
/// written the registry. See [`TestCp::wait_for_inbound_workers`].
pub fn wait_for_inbound_workers(cp: &Arc<Cp>) -> bool {
    barrier(cp, "inbound workers to finish", || {
        cp.inbound_workers_for_test() == 0
    })
}

/// Pauses spawn scheduling before a test submits an operation. Workers already
/// running are unaffected. [`resume_spawn_workers`] starts workers for the
/// queued durable records.
pub fn pause_spawn_workers(cp: &Arc<Cp>) {
    cp.set_spawn_workers_paused(true);
}

pub fn resume_spawn_workers(cp: &Arc<Cp>) {
    cp.set_spawn_workers_paused(false);
    cp.recover_spawn_operations();
}

/// Waits for the recovery/worker queue to settle, as
/// [`wait_for_inbound_workers`] does for inbound workers.
pub fn wait_for_spawn_workers_idle(cp: &Arc<Cp>) -> bool {
    barrier(cp, "spawn workers to go idle", || {
        cp.spawn_workers_idle_for_test()
    })
}

fn barrier(cp: &Cp, what: &str, done: impl Fn() -> bool) -> bool {
    match proto::testing::try_wait(what, || Ok(done().then_some(()))) {
        Ok(()) => true,
        Err(failure) => {
            eprintln!("{failure}\n{}", DaemonState::of(cp, None));
            false
        }
    }
}

/// What a failing wait prints: enough to tell "still working" from "idle and
/// wrong", read without blocking on anything a test may be holding.
pub struct DaemonState {
    inbound_workers: usize,
    spawn_idle: bool,
    outbox_len: usize,
    delivered_target: u64,
    /// What a [`CollectedLink`] has read, if the test installed one.
    collected: Option<u64>,
    /// `(model_id, state, shim connected)`; `None` while the registry is busy.
    rows: Option<Vec<(String, crate::registry::ResidentState, bool)>>,
}

impl DaemonState {
    fn of(cp: &Cp, collected: Option<u64>) -> Self {
        DaemonState {
            inbound_workers: cp.inbound_workers_for_test(),
            spawn_idle: cp.spawn_workers_idle_for_test(),
            outbox_len: cp.outbox.len(),
            delivered_target: cp.outbox.delivered_target(),
            collected,
            rows: cp.resident_rows_for_test(),
        }
    }

    /// No worker running and nothing left to deliver: whatever a wait was
    /// waiting for, nothing in flight will make it true.
    pub fn idle(&self) -> bool {
        self.inbound_workers == 0
            && self.spawn_idle
            && self.outbox_len == 0
            && self
                .collected
                .is_none_or(|read| read >= self.delivered_target)
    }
}

impl std::fmt::Display for DaemonState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "daemon state: {} inbound workers running; spawn workers {}; outbox holds {}, ",
            self.inbound_workers,
            if self.spawn_idle { "idle" } else { "busy" },
            self.outbox_len,
        )?;
        match self.collected {
            Some(read) => write!(f, "link read {read} of {}", self.delivered_target)?,
            None => write!(f, "{} handed to the link", self.delivered_target)?,
        }
        match &self.rows {
            None => write!(f, "\n  registry: held by another transaction")?,
            Some(rows) if rows.is_empty() => write!(f, "\n  registry: no records")?,
            Some(rows) => {
                for (id, state, connected) in rows {
                    let shim = if *connected {
                        "connected"
                    } else {
                        "not connected"
                    };
                    write!(f, "\n  {id}: {}, shim {shim}", state.as_wire())?;
                }
            }
        }
        if self.idle() {
            write!(
                f,
                "\ndaemon idle: the condition is false; waiting longer cannot help"
            )?;
        }
        Ok(())
    }
}

/// Holds exactly the next reserved child before its final pre-launch checks.
/// The returned entry signal proves reservation is already durable; dropping
/// the release sender also opens the barrier.
pub fn gate_next_spawn_after_reservation(
    cp: &Arc<Cp>,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    cp.gate_next_spawn_after_reservation()
}

/// Persists a terminal operation plus an otherwise-real reserved child row,
/// stopping at the same cross-file crash boundary that restart cleanup owns.
pub fn seed_terminal_cleanup_crash_state(
    cp: &Cp,
    parent_id: &str,
    child_name: &str,
) -> (String, String) {
    cp.seed_terminal_cleanup_crash_state(parent_id, child_name)
        .expect("seed terminal cleanup crash fixture")
}

/// Persists a complete child reservation at the pre-launch or possibly-started
/// crash boundary, including the matching independently addressable registry
/// row and authority/resource metadata.
pub fn seed_reserved_spawn_crash_state(
    cp: &Cp,
    parent_id: &str,
    child_name: &str,
) -> (String, String) {
    cp.seed_spawn_crash_state(parent_id, child_name, crate::spawn::LaunchPhase::Reserved)
        .expect("seed Reserved spawn crash fixture")
}

/// Persists a complete child reservation at the possibly-started crash
/// boundary without invoking the launcher.
pub fn seed_may_have_started_spawn_crash_state(
    cp: &Cp,
    parent_id: &str,
    child_name: &str,
) -> (String, String) {
    cp.seed_spawn_crash_state(
        parent_id,
        child_name,
        crate::spawn::LaunchPhase::MayHaveStarted,
    )
    .expect("seed MayHaveStarted spawn crash fixture")
}

/// Appends a claimed durable bound-refusal event but deliberately stops before
/// its outbox ack, reproducing the append-before-ack crash boundary.
pub fn seed_bound_refusal_append_before_ack(cp: &Cp, parent_id: &str) -> String {
    cp.seed_bound_refusal_append_before_ack(parent_id)
        .expect("seed bound-refusal append-before-ack fixture")
}

/// Injects one transient terminal projection receipt write failure.
pub fn fail_next_terminal_projection_ack(cp: &Cp, operation_id: &str) {
    cp.fail_next_terminal_projection_ack(operation_id);
}

/// Releases a fixture claim so production recovery can retry its pending event.
pub fn release_bound_refusal_claim(cp: &Cp, event_id: &str) {
    cp.release_bound_refusal_claim(event_id);
}

/// Injects one transient bound-refusal outbox acknowledgement write failure.
pub fn fail_next_bound_refusal_ack(cp: &Cp, event_id: &str) {
    cp.fail_next_bound_refusal_ack(event_id)
        .expect("bound-refusal fixture event exists");
}

/// Registers a shim connection directly, without a real resident behind it.
/// See [`TestCp::connect_shim`].
pub fn connect_shim(cp: &Arc<Cp>, model_id: &str) -> UnixStream {
    cp.connect_shim(model_id)
}

/// Drops the current test shim registration without waiting for a peer EOF.
pub fn drop_shim(cp: &Cp, model_id: &str) -> bool {
    cp.drop_shim_for_test(model_id)
}

/// A shim connection that gives up on a write after `write_timeout`. See
/// [`TestCp::connect_stalled_shim`].
pub fn connect_stalled_shim(cp: &Arc<Cp>, model_id: &str, write_timeout: Duration) -> UnixStream {
    cp.connect_stalled_shim(model_id, write_timeout)
}

/// Delivers Noise-authenticated chat over the live shim. See
/// [`TestCp::send_to_resident`].
pub fn send_to_resident(cp: &Cp, model_id: &str, text: &str) -> anyhow::Result<()> {
    cp.send_to_resident(model_id, text)
}

/// Validates an envelope against the currently registered, kernel-authenticated
/// owner connection, as if it had arrived on that connection.
pub fn validate_current_native_envelope(
    cp: &Cp,
    owner_id: &str,
    envelope: &crate::native::NativeEventEnvelope,
) -> anyhow::Result<()> {
    cp.validate_current_native_envelope_for_test(owner_id, envelope)
}

/// Drives the native dispatcher with a deterministic action between its first
/// authorization snapshot and its final pre-write recheck.
pub fn send_native_before_final_check(
    cp: &Cp,
    model_id: &str,
    text: &str,
    before_final_check: impl FnOnce(),
) -> anyhow::Result<()> {
    cp.send_to_native_resident_before_final_check_for_test(model_id, text, before_final_check)
}

/// Drives cancellation with a deterministic lifecycle or route change between
/// its first identity snapshot and final authenticated dispatch check.
pub fn cancel_native_before_final_check(
    cp: &Cp,
    model_id: &str,
    generation: u64,
    nonce: &str,
    before_final_check: impl FnOnce(),
) -> anyhow::Result<&'static str> {
    cp.cancel_native_before_final_check_for_test(model_id, generation, nonce, before_final_check)
}

/// Holds the native dispatch at the socket-write boundary for lock-scope tests.
pub fn send_native_with_write_held(
    cp: &Cp,
    model_id: &str,
    text: &str,
    before_write: impl FnOnce(),
) -> anyhow::Result<()> {
    cp.send_to_native_resident_with_write_held_for_test(model_id, text, before_write)
}

/// Advances the durable store through a terminal/re-activation generation
/// boundary, for the native dispatch race test.
pub fn advance_native_generation(cp: &Cp, model_id: &str) -> anyhow::Result<()> {
    cp.advance_native_store_generation_for_test(model_id)
}

/// Annotates an unverified connection claim only when the record remains
/// `Starting` and its unit is positively gone. See
/// [`TestCp::note_refused_connection`].
pub fn note_refused_connection(cp: &Cp, model_id: &str) {
    cp.note_refused_connection(model_id);
}

/// Records one harness record as if a resident had just produced it. See
/// [`TestCp::record_trace`].
pub fn record_trace(cp: &Cp, model_id: &str, record: serde_json::Value) -> anyhow::Result<()> {
    cp.record_trace(model_id, record)
}

pub fn record_trace_silently(
    cp: &Cp,
    model_id: &str,
    record: serde_json::Value,
) -> anyhow::Result<()> {
    cp.record_trace_silently_for_test(model_id, record)
}

/// Records a control-plane bookkeeping record without `record_trace`'s
/// escalation to a kill on failure. See `Cp::record_marker`'s doc comment for
/// its purpose. Valid only on a `Cp` built with `Cp::new` or
/// `CpBuilder::bind`: on any other, that method's `debug_assert!` fails.
pub fn record_marker(cp: &Cp, model_id: &str, record: serde_json::Value) -> anyhow::Result<()> {
    cp.record_marker(model_id, record)
}

/// How many trace reads this control plane's store has served, any of which
/// may parse a whole channel, for a test asserting that a lifecycle path
/// performed none. See
/// `TraceStore::range_reads` for why the count exists and what a caller does
/// with it: the number on its own means nothing, and the assertion is always
/// that it did not move across a span of work.
pub fn trace_range_reads(cp: &Cp) -> u64 {
    cp.trace_range_reads()
}

/// Makes every later trace append for `model_id` fail, including appends to
/// a channel file that is already open and written, which no filesystem trick
/// from outside the store can refuse.
pub fn fail_trace_appends(cp: &Cp, model_id: &str) {
    cp.fail_trace_appends_for_test(model_id);
}

/// Whether a resident's shim connection is still held. A test polls it to
/// wait for the connection-close handler, which runs on the adapter thread
/// and takes the model's stop gate, to finish, instead of sleeping.
pub fn shim_is_connected(cp: &Cp, model_id: &str) -> bool {
    cp.shim_is_connected(model_id)
}

/// Publishes the activity map if it differs from the last one published.
/// See [`TestCp::publish_models_if_changed`].
pub fn publish_models_if_changed(cp: &Cp, map: proto::payload::Activity) -> anyhow::Result<bool> {
    cp.publish_models_if_changed(map)
}

/// Clears the last published activity map, so the next map is published even
/// when unchanged. See [`TestCp::forget_published_models`].
pub fn forget_published_models(cp: &Cp) {
    cp.forget_published_models();
}

/// Moves every pending approval's stamp into the past, so an expiry can be
/// exercised without waiting one out. See [`TestCp::age_pending_approvals`].
pub fn age_pending_approvals(cp: &Cp, by: Duration) {
    cp.age_pending_approvals(by);
}

/// Registers a pending request as if the resident's harness had just asked
/// it. See [`TestCp::on_approval_requested`].
pub fn on_approval_requested(
    cp: &Cp,
    model_id: String,
    request: ApprovalRequest,
) -> anyhow::Result<()> {
    cp.on_approval_requested(model_id, request)
}

/// Answers a pending request, reporting whether it was answered. See
/// [`TestCp::resolve_approval`].
pub fn resolve_approval(
    cp: &Cp,
    model_id: &str,
    request_id: &str,
    decision: Decision,
    by: Answered,
) -> Resolution {
    cp.resolve_approval(model_id, request_id, decision, by)
}

/// Persists a typed write-grant request through the same daemon-owned seam
/// used by MCP admission; `true` means a new card was created, `false` a
/// byte-identical duplicate reused the already durable request.
pub fn request_write_grant(
    cp: &Cp,
    model_id: String,
    operation_id: String,
    binding: crate::pending::PendingWriteGrant,
    request: ApprovalRequest,
) -> anyhow::Result<bool> {
    cp.on_write_grant_requested(model_id, operation_id, binding, request)
}

pub fn request_access(
    cp: &Cp,
    owner_id: &str,
    path: &str,
    reason: &str,
) -> crate::adapter::McpResponse {
    cp.request_access(owner_id, path, reason)
}

pub fn approve_write_grant(
    cp: &Cp,
    model_id: &str,
    request_id: &str,
    operation_id: &str,
    decision: &str,
) -> &'static str {
    cp.approve_write_grant(model_id, request_id, operation_id, decision)
}

pub fn approve_write_grant_at(
    cp: &Cp,
    model_id: &str,
    request_id: &str,
    operation_id: &str,
    decision: &str,
    now_ms: u64,
) -> &'static str {
    cp.approve_write_grant_at_for_test(model_id, request_id, operation_id, decision, now_ms, now_ms)
}

pub fn approve_write_grant_at_readings(
    cp: &Cp,
    model_id: &str,
    request_id: &str,
    operation_id: &str,
    decision: &str,
    before_gate_ms: u64,
    after_gate_ms: u64,
) -> &'static str {
    cp.approve_write_grant_at_for_test(
        model_id,
        request_id,
        operation_id,
        decision,
        before_gate_ms,
        after_gate_ms,
    )
}

pub fn with_stop_gate_held<T>(cp: &Cp, model_id: &str, body: impl FnOnce() -> T) -> T {
    cp.with_stop_gate_for_test(model_id, body)
}

/// Expires every pending request older than the expiry window. See
/// [`TestCp::sweep_expired_approvals`].
pub fn sweep_expired_approvals(cp: &Cp) {
    cp.sweep_expired_approvals();
}

/// Drops a resident's pending requests, for a resident confirmed down. See
/// [`TestCp::drop_pending_approvals`].
pub fn drop_pending_approvals(cp: &Cp, model_id: &str) {
    cp.drop_pending_approvals(model_id);
}

/// Counts the pending requests of each resident. It reads only the in-memory
/// pending map, so a test can use it to detect another thread holding that
/// map's lock longer than allowed. See
/// [`TestCp::pending_approval_counts`].
pub fn pending_approval_counts(cp: &Cp) -> HashMap<String, usize> {
    cp.pending_approval_counts()
}

/// Sets a resident's session id directly, without a real `claude --resume`
/// line to parse it from. See [`TestCp::set_session`].
pub fn set_session(cp: &Cp, model_id: &str, sid: &str) -> anyhow::Result<()> {
    cp.set_session(model_id, sid)
}

/// Holds the registry transaction open until the returned guard is dropped,
/// so a test can decide which of two racing writers reaches the registry
/// first.
///
/// Built from an ordinary transaction on a thread of its own rather than by
/// exposing the gate's mutex: a test needs other writers queued behind a
/// transaction, and a borrowed `MutexGuard` would tie the guard's lifetime to
/// the `Cp` and add a second way of taking that lock to the crate.
/// [`hold_registry_lock`] returns only once the transaction is inside the
/// gate, so other writers are certain to queue behind it.
pub struct HeldRegistry {
    release: Option<std::sync::mpsc::Sender<()>>,
    holder: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HeldRegistry {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(holder) = self.holder.take() {
            let _ = holder.join();
        }
    }
}

pub fn hold_registry_lock(cp: &Arc<Cp>) -> HeldRegistry {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = {
        let cp = cp.clone();
        std::thread::spawn(move || {
            let _ = cp.hold_registry(entered_tx, release_rx);
        })
    };
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the registry transaction was never entered");
    HeldRegistry {
        release: Some(release_tx),
        holder: Some(holder),
    }
}

/// One reconciliation pass over the registry, for a test that drives the pass
/// instead of waiting out its loop. See [`TestCp::reconcile_once`].
pub fn reconcile_once(cp: &Cp) {
    cp.reconcile_once();
}

/// The drain half of `reconcile_loop`'s own pass, on its own — see
/// `Cp::reconcile_once`'s doc comment for why it is not folded in there.
/// Effective only on a `Cp` built with `Cp::new` or `CpBuilder::bind`: on an
/// unbound one, which is a one-shot process and must not write the trace, the
/// drain returns without writing.
pub fn drain_marks_once(cp: &Cp) {
    cp.drain_marks_once();
}

/// Performs one model's pending writes (lifecycle marks and any pending held
/// period), for a test that needs that model alone rather than a whole pass.
pub fn drain_marks_for(cp: &Cp, model_id: &str) {
    cp.drain_marks_for(model_id);
}

/// Carries a session's held period across from a transcript under `home`,
/// exactly as a pick-up does.
///
/// `home` is a parameter because the daemon's own is read from the process
/// environment when it is built, and a test that arranged a held period would
/// otherwise have to write a transcript into the operator's real
/// `~/.claude/projects` — or change `HOME` out from under every other test in
/// the process. This helper cannot check that production passes the daemon's
/// own home. That is a single argument at the pick-up's call site.
pub fn import_held_period(cp: &Cp, model_id: &str, home: &Path) {
    cp.import_held_period_from(model_id, home);
}

/// Starts the loops a running daemon holds besides its link — the adapter
/// accept loop, the heartbeat, and reconciliation, whose first pass runs
/// immediately. For a test of what a daemon does when it *starts*, rather than
/// of a pass driven by hand. Pair it with [`shutdown`], or the threads outlive
/// the test.
pub fn spawn_daemon_loops(cp: &Arc<Cp>) {
    cp.spawn_daemon_loops();
}

/// Replays durable terminal spawn outcomes just as daemon startup does. Kept
/// as a test seam so restart recovery can be tested without signal handlers.
pub fn recover_spawn_operations(cp: &Arc<Cp>) {
    cp.recover_spawn_operations();
}

/// Tells every loop to stop, the way `tunel-cp`'s own shutdown does.
pub fn shutdown(cp: &Cp) {
    cp.shutdown();
}

/// Runs one reconciler pass so execution-kind boundaries can count launcher
/// probes in a deterministic integration test.
pub fn reconcile_records(cp: &Cp) {
    cp.reconcile_records();
}

pub fn reconcile_native_owner_effects(cp: &Cp) -> anyhow::Result<()> {
    cp.reconcile_native_owner_effects_for_test()
}

/// Lists a device-supplied directory the way a `browse` frame does. See
/// [`TestCp::list_dir`].
pub fn list_dir(cp: &Cp, requested: &str) -> anyhow::Result<Listing> {
    cp.list_dir(requested).map_err(|(_, error)| error)
}

/// Starts a resident without a prompt, recording the conventional mandate
/// path the way a `launch` frame does. See [`TestCp::launch_from_wire`].
pub fn launch_from_wire(cp: &Cp, requested: &str, create: bool) -> anyhow::Result<String> {
    cp.launch_from_wire(requested, create)
}

/// Relaunches a stopped session the way a `resume` frame does. See
/// [`TestCp::resume_resident`].
pub fn resume_resident(
    cp: &Cp,
    model_id: &str,
    prompt: Option<String>,
) -> anyhow::Result<&'static str> {
    cp.resume_resident(model_id, prompt)
}

/// Removes a down resident's trace and registry record the way a `forget`
/// frame does. See [`TestCp::forget_resident`].
pub fn forget_resident(cp: &Cp, model_id: &str) -> anyhow::Result<&'static str> {
    cp.forget_resident(model_id)
}

/// Counts native-store replacements since this daemon opened, so bulk
/// retirement tests can distinguish one snapshot from a per-id rewrite.
pub fn native_store_save_count(cp: &Cp) -> usize {
    cp.native_store_save_count_for_test()
}

/// Pushes one message onto a hand-built outbox queue the way production
/// does, supplying the counters a live `Cp` passes to `Outbox`'s enqueue. A
/// test of the queue cap builds the queue itself and has no `Cp` to take
/// those counters from.
pub fn enqueue(queue: &mut std::collections::VecDeque<CpToTun>, msg: CpToTun) {
    crate::daemon::outbox::Outbox::enqueue_for_test(queue, msg);
}

impl std::ops::Deref for TestCp {
    type Target = Cp;
    fn deref(&self) -> &Cp {
        &self.cp
    }
}

pub struct CpBuilder {
    cfg: CpConfig,
    launcher: Arc<dyn ResidentLauncher>,
    /// Where found Claude Code processes and their transcripts are read from.
    /// The projects directory defaults to one under the test's own directory,
    /// so no test reads the operator's real transcripts by accident.
    found_scan: crate::daemon::found::FoundScanConfig,
    /// The `tunel-sandbox` residents are started through; the production
    /// path unless a test names its own.
    sandbox_bin: Option<PathBuf>,
    tuning: crate::daemon::daemon_parts::DaemonTuning,
    /// How apps run, their ports and the supervisor's clock. By default apps
    /// run as children recorded under the test's own directory, on the
    /// compiled port range. A test that keeps this default opens no app.
    apps: crate::daemon::AppConfig,
}

/// A deterministic seam for coordinator crash/persistence barriers. Faults
/// are one-shot and affect only the next matching route on this test Cp.
pub use crate::daemon::coordinator::CoordinatorFault;

pub fn inject_coordinator_fault(cp: &crate::daemon::Cp, fault: CoordinatorFault) {
    cp.test_hooks.inject_coordinator_fault(fault);
}

/// Enables the otherwise default-false resident-launch MCP gate on one test
/// control plane, so the positive path can be checked without claiming a live
/// model-selected compatibility result.
pub fn set_mcp_launch_resident_enabled_for_test(cp: &crate::daemon::Cp, enabled: bool) {
    cp.test_hooks.set_mcp_launch_resident_override(enabled);
}

pub fn set_resident_state(
    cp: &crate::daemon::Cp,
    model_id: &str,
    state: crate::registry::ResidentState,
) -> anyhow::Result<()> {
    cp.set_resident_state_for_test(model_id, state)
}

pub fn reconcile_retirements(cp: &crate::daemon::Cp) -> anyhow::Result<()> {
    cp.reconcile_retirements()
}

pub fn reconcile_coordinator_messages(cp: &crate::daemon::Cp) -> anyhow::Result<()> {
    cp.reconcile_coordinator_messages()
}

pub fn pause_next_coordinator_projection(
    cp: &crate::daemon::Cp,
) -> (Arc<std::sync::Barrier>, Arc<std::sync::Barrier>) {
    let selected = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    cp.test_hooks
        .set_coordinator_projection_barrier(selected.clone(), release.clone());
    (selected, release)
}

pub fn pause_after_retirement_capacity_preflight(
    cp: &crate::daemon::Cp,
) -> (Arc<std::sync::Barrier>, Arc<std::sync::Barrier>) {
    let selected = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    cp.test_hooks
        .set_coordinator_retirement_preflight_barrier(selected.clone(), release.clone());
    (selected, release)
}

/// One-shot signal hook after forget's evidence checks and before admission.
/// The resident stop gate and cross-process lifecycle claim remain held.
pub fn pause_before_retirement_admission_for_test(cp: &Cp, hook: Arc<dyn Fn(&str) + Send + Sync>) {
    cp.test_hooks.set_retirement_admission(hook);
}

pub fn reconcile_coordinator_messages_at(
    cp: &crate::daemon::Cp,
    now_ms: u64,
) -> anyhow::Result<()> {
    cp.reconcile_coordinator_messages_at_for_test(now_ms)
}

pub fn open_message_journal_with_limits(
    store_dir: &Path,
    limits: crate::message_journal::MessageJournalLimits,
) -> anyhow::Result<crate::message_journal::MessageJournal> {
    crate::message_journal::MessageJournal::open_with_limits(store_dir, limits)
}

pub fn open_exchange_registry_with_limits(
    store_dir: &Path,
    limits: crate::exchange::ExchangeRegistryLimits,
) -> anyhow::Result<crate::exchange::ExchangeRegistry> {
    crate::exchange::ExchangeRegistry::open_with_limits(store_dir, limits)
}

/// Locates the `tunel-resident` binary cargo built alongside whatever is
/// calling this.
///
/// `env!("CARGO_BIN_EXE_tunel-resident")` only resolves inside the compile
/// unit of an integration test or bench target; this module is compiled as
/// part of the lib itself, where that variable is absent at compile time, so
/// it cannot be baked in with the macro. The primary path is instead derived
/// from this process's own location: a `cargo test` binary always lives at
/// `target/<profile>/deps/<name>-<hash>`, two directories below the sibling
/// binaries cargo built alongside it, `tunel-resident` among them. Cargo also
/// exports `CARGO_BIN_EXE_tunel-resident` into a test binary's *runtime*
/// environment — but only because that is how `cargo test` happens to invoke
/// it, not a property of the binary itself, so it is kept only as a fallback:
/// running the compiled test executable directly (a debugger, an IDE, `cargo
/// nextest`) does not set it, while `current_exe()` still resolves.
fn resident_bin_path() -> PathBuf {
    let from_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("tunel-resident")));
    if let Some(path) = &from_exe {
        if path.exists() {
            return path.clone();
        }
    }
    let from_env = std::env::var("CARGO_BIN_EXE_tunel-resident").ok();
    if let Some(raw) = &from_env {
        let path = PathBuf::from(raw);
        if path.exists() {
            return path;
        }
    }
    panic!(
        "could not locate the tunel-resident binary for a test control plane: neither {} \
         (derived from this test binary's own location via current_exe()) nor \
         CARGO_BIN_EXE_tunel-resident ({}) pointed at a file that exists; pass one explicitly \
         with CpBuilder::resident_bin if this is not running under `cargo test`",
        from_exe
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<current_exe() unavailable>".to_string()),
        from_env.as_deref().unwrap_or("<unset>"),
    );
}

impl CpBuilder {
    pub fn new(dir: &Path) -> Self {
        init_test_logging();
        Self {
            cfg: CpConfig {
                registry_path: dir.join("registry.json"),
                store_dir: dir.join("store"),
                adapter_socket: dir.join("adapter.sock"),
                tunnel_socket: dir.join("cp.sock"),
                resident_bin: resident_bin_path(),
                claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh")
                    .into(),
                codex_bin: "codex".to_string(),
                allowed_tools: None,
                heartbeat_ms: 10_000,
                browse_root: None,
                preview_socket: None,
                // The shipped ceilings. A test that exercises a ceiling sets
                // its own value.
                memory_max: "8G".to_string(),
                tasks_max: 4096,
                cpu_weight: 50,
                trace_cap_bytes: crate::store::DEFAULT_TRACE_CAP_BYTES,
            },
            launcher: Arc::new(ChildLauncher::default()),
            sandbox_bin: None,
            tuning: Default::default(),
            apps: crate::daemon::AppConfig::new(
                Arc::new(crate::app::launch::ChildAppLauncher::new(
                    dir.join("app-children.json"),
                )),
                proto::app::APP_PORTS,
            ),
            found_scan: crate::daemon::found::FoundScanConfig {
                proc_root: PathBuf::from("/proc"),
                projects_dir: dir.join("claude-projects"),
            },
        }
    }

    /// Reads found processes from `proc_root` (a tree in `/proc`'s shape) and
    /// their transcripts from `projects_dir` (in `~/.claude/projects`' shape).
    pub fn found_scan(mut self, proc_root: PathBuf, projects_dir: PathBuf) -> Self {
        self.found_scan = crate::daemon::found::FoundScanConfig {
            proc_root,
            projects_dir,
        };
        self
    }

    fn with_found_scan(&self, mut cp: Cp) -> Cp {
        cp.found_scan = self.found_scan.clone();
        if let Some(bin) = &self.sandbox_bin {
            cp.sandbox_bin = bin.clone();
        }
        cp
    }

    /// Starts residents through `bin` instead of the installed sandbox.
    pub fn sandbox_bin(mut self, bin: PathBuf) -> Self {
        self.sandbox_bin = Some(bin);
        self
    }

    pub fn resident_bin(mut self, bin: PathBuf) -> Self {
        self.cfg.resident_bin = bin;
        self
    }

    pub fn browse_root(mut self, root: Option<PathBuf>) -> Self {
        self.cfg.browse_root = root;
        self
    }

    pub fn preview_socket(mut self, sock: Option<PathBuf>) -> Self {
        self.cfg.preview_socket = sock;
        self
    }

    pub fn launcher(mut self, launcher: Arc<dyn ResidentLauncher>) -> Self {
        self.launcher = launcher;
        self
    }

    /// Runs apps through `launcher` instead of as children.
    pub fn app_launcher(mut self, launcher: Arc<dyn crate::app::launch::AppLauncher>) -> Self {
        self.apps.launcher = launcher;
        self
    }

    /// The public ports apps may be given: a test reserves its own, never the
    /// compiled range.
    pub fn app_ports(mut self, ports: std::ops::RangeInclusive<u16>) -> Self {
        self.apps.ports = ports;
        self
    }

    /// The clock the app supervisor reads its deadlines from.
    pub fn app_clock(mut self, clock: crate::app::supervisor::Clock) -> Self {
        self.apps.clock = clock;
        self
    }

    /// Injects smaller coordinator control-store ceilings for bounded
    /// admission and recovery tests. Production constructors use the fixed
    /// module constants and expose no runtime tuning.
    pub fn coordinator_store_limits_for_test(
        mut self,
        message_limits: crate::message_journal::MessageJournalLimits,
        exchange_limits: crate::exchange::ExchangeRegistryLimits,
    ) -> Self {
        self.tuning.coordinator_limits = Some((message_limits, exchange_limits));
        self
    }

    /// Shrinks the diagnostics writer's queue so a test can fill it with a
    /// few pieces.
    pub fn diagnostics_queue(mut self, pieces: usize) -> Self {
        self.tuning.diagnostics_queue = pieces;
        self
    }

    pub fn heartbeat_ms(mut self, ms: u64) -> Self {
        self.cfg.heartbeat_ms = ms;
        self
    }

    /// Sets the per-channel trace ceiling for bounded-store recovery fixtures.
    pub fn trace_cap_bytes(mut self, bytes: u64) -> Self {
        self.cfg.trace_cap_bytes = bytes;
        self
    }

    pub fn claude_bin(mut self, bin: impl Into<String>) -> Self {
        self.cfg.claude_bin = bin.into();
        self
    }

    pub fn codex_bin(mut self, bin: impl Into<String>) -> Self {
        self.cfg.codex_bin = bin.into();
        self
    }

    pub fn allowed_tools(mut self, tools: Option<String>) -> Self {
        self.cfg.allowed_tools = tools;
        self
    }

    /// Overrides the default `<dir>/cp.sock`, for a test standing in for
    /// `tunneld` with its own already-bound listener elsewhere — a fake
    /// tunnel shared by several control planes in one test file, say, rather
    /// than one this builder's own directory would give each of them.
    pub fn tunnel_socket(mut self, path: PathBuf) -> Self {
        self.cfg.tunnel_socket = path;
        self
    }

    pub fn config(&self) -> CpConfig {
        self.cfg.clone()
    }

    /// `Cp::open`, never `Cp::new`: open creates the trace store and the
    /// registry's parent and binds nothing, where `new` claims the singleton
    /// guard and binds the adapter socket. A test that wants the daemon's
    /// listener builds with [`CpBuilder::bind`] and calls [`serve_adapter`].
    pub fn open(&self) -> Arc<Cp> {
        Arc::new(
            self.with_found_scan(
                Cp::open_with_apps(self.cfg.clone(), self.launcher.clone(), self.apps.clone())
                    .expect("open a test control plane"),
            ),
        )
    }

    /// `Cp::new`, which claims the singleton guard and binds the adapter
    /// socket. `serve_adapter` needs a socket a resident's shim can reach, and
    /// only a control plane built this way has one. (`connect_shim` registers a
    /// socket pair and works on either.) This builder's socket paths are under
    /// its own tempdir (`CpBuilder::new`), so binding does not collide with
    /// another test's control plane.
    pub fn bind(&self) -> Arc<Cp> {
        self.try_bind().expect("bind a test control plane")
    }

    /// Fallible counterpart to [`CpBuilder::bind`] for tests that must assert
    /// startup refusal, including the production adapter singleton fence.
    pub fn try_bind(&self) -> anyhow::Result<Arc<Cp>> {
        let cp = Cp::new_with_tuning_for_test(
            self.cfg.clone(),
            self.launcher.clone(),
            self.apps.clone(),
            self.tuning,
        );
        let cp = self.with_found_scan(cp?);
        // Start admitted, and keep unrelated tests healthy if they run loops.
        // Dedicated disk-policy tests replace these inputs explicitly.
        cp.set_disk_admission_for_test(crate::resident_slice::DiskDecision::Allowed);
        use_healthy_disk(&cp);
        Ok(Arc::new(cp))
    }

    /// The common case: a fresh temporary directory and default everything.
    pub fn new_temp() -> TestCp {
        Self::new_temp_with(|b| b)
    }

    pub fn new_temp_collecting() -> TestCp {
        let cp = Self::new_temp();
        cp.collect_link();
        cp
    }

    pub fn new_temp_with(f: impl FnOnce(CpBuilder) -> CpBuilder) -> TestCp {
        let dir = tempfile::tempdir().expect("tempdir");
        let builder = f(CpBuilder::new(dir.path()));
        let cfg = builder.config();
        let cp = builder.open();
        TestCp {
            cp,
            dir,
            cfg,
            link: Mutex::new(None),
        }
    }
}

/// Routes the daemon's own `tracing` lines into the test's captured output, so
/// a failing test shows them and a passing one shows nothing. `RUST_LOG`
/// overrides the default of `debug` for this project's crates.
fn init_test_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let default = "warn,tunel_cp=debug,tunneld=debug,proto=debug";
    let targets = crate::logging::log_targets(std::env::var("RUST_LOG").ok().as_deref(), default);
    // `fmt()` alone stops at INFO before `targets` is asked, so the default
    // of `debug` would never take effect without opening the ceiling here.
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish()
        .with(targets)
        .try_init();
}

/// A stand-in for `tunneld` at the other end of the link.
///
/// It reads the same newline-delimited `CpToTun` the real tunnel reads, so a
/// test asserting on it is asserting on what the daemon actually sent rather
/// than on what its outbox happened to be holding.
///
/// Cheap to clone: every clone shares the same accumulated messages and the
/// same "has dialing started" flag, so `TestCp` can keep one internally for
/// its own `sent`/`bodies`/`records`/`notifications` while still handing the
/// caller of `collect_link` a fully-functional handle of their own.
#[derive(Clone)]
pub struct CollectedLink {
    cp: Arc<Cp>,
    sent: Arc<Mutex<Vec<CpToTun>>>,
    peer: Arc<Mutex<Option<UnixStream>>>,
    /// Set the first time a caller needs the daemon to dial this link, never
    /// at construction time. A test that fills the outbox to capacity before
    /// asking what was sent (see
    /// `a_message_evicted_from_a_full_outbox_is_not_reported_as_sent` in
    /// `tests/testing_surface.rs`) depends on nothing draining that outbox
    /// meanwhile. A dial loop started at construction would deliver messages
    /// while the test queues them, so whether the cap is reached, and any
    /// message evicted, would depend on timing.
    dial_started: Arc<AtomicBool>,
}

/// Bounds how long a test waits for delivery to finish. A loopback socket
/// moves a handful of JSON lines far faster, so this expires only when
/// delivery has stalled.
const QUIET_TIMEOUT: Duration = Duration::from_secs(5);

const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Starts the daemon's dial loop the first time anything needs it, and only
/// then — see the comment on `CollectedLink::dial_started`.
fn ensure_dialing(cp: &Arc<Cp>, dial_started: &AtomicBool) {
    if !dial_started.swap(true, Ordering::SeqCst) {
        let runner = cp.clone();
        std::thread::spawn(move || crate::daemon::link::run_link(&runner));
    }
}

/// Polls until delivery is actually complete — the outbox is empty and the
/// collector has read at least as many messages as the daemon ever queued and
/// did not evict — or panics after `QUIET_TIMEOUT` naming both counts.
///
/// A fixed quiet interval is not a substitute: "nothing arrived for N ms"
/// does not mean every message has arrived, and any N either fails under load
/// or slows the suite. `Outbox::len` and `Outbox::delivered_target` give an
/// exact condition with no duration to tune.
fn wait_for_delivery(cp: &Cp, sent: &Mutex<Vec<CpToTun>>) {
    let deadline = Instant::now() + QUIET_TIMEOUT;
    loop {
        let outbox_len = cp.outbox.len();
        let target = cp.outbox.delivered_target();
        let collected = sent.lock().expect("sent").len() as u64;
        if outbox_len == 0 && collected >= target {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out after {QUIET_TIMEOUT:?} waiting for delivery to complete; the outbox \
                 holds {outbox_len} messages and the collector has read {collected} of {target} \
                 queued"
            );
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

impl CollectedLink {
    /// Closes the accepted test-side link. Useful when a test needs to prove a
    /// full daemon restart in-process: the production link reader remains
    /// blocked until its peer closes, just as it does in a real disconnect.
    pub fn close(&self) {
        if let Some(peer) = self.peer.lock().expect("collector peer").take() {
            let _ = peer.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Waits until everything queued before this call has actually been
    /// written and read back, so a test does not race the drainer. The first
    /// call on any clone of this link is also what starts the daemon actually
    /// dialing it — see `CollectedLink::dial_started`.
    pub fn drain(&self) {
        ensure_dialing(&self.cp, &self.dial_started);
        wait_for_delivery(&self.cp, &self.sent);
    }

    /// Every message the daemon wrote to the link, waiting first for delivery
    /// to actually complete so a test does not read a snapshot mid-flight.
    pub fn sent(&self) -> Vec<CpToTun> {
        ensure_dialing(&self.cp, &self.dial_started);
        wait_for_delivery(&self.cp, &self.sent);
        self.sent.lock().expect("sent").clone()
    }

    /// Published bodies of one frame kind, oldest first.
    pub fn bodies(&self, kind: &str) -> Vec<serde_json::Value> {
        self.sent()
            .into_iter()
            .filter_map(|m| match m {
                // A missing body maps to `Null` rather than dropping the
                // frame, so a bodyless frame of the requested kind still
                // counts. Otherwise a test asserting an empty result would
                // pass while such a frame had been sent.
                CpToTun::Deliver { frame, .. } if frame.kind == kind => {
                    Some(frame.body.unwrap_or(serde_json::Value::Null))
                }
                _ => None,
            })
            .collect()
    }

    /// Published records of one `tunel` subtype, oldest first.
    ///
    /// Matched by body content alone: a `tunel`-authored record (an approval
    /// card, an activity map) is carried by
    /// the same `trace`-kind frame as everything else the harness produced,
    /// and only `body.type == "tunel"` says which of those it is.
    pub fn records(&self, subtype: &str) -> Vec<serde_json::Value> {
        self.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Deliver { frame, .. } => frame.body,
                _ => None,
            })
            .filter(|body| {
                body.get("type").and_then(|t| t.as_str()) == Some("tunel")
                    && body.get("subtype").and_then(|s| s.as_str()) == Some(subtype)
            })
            .collect()
    }

    /// `(kind, model_id)` for every push notification queued, oldest first.
    pub fn notifications(&self) -> Vec<(String, Option<String>)> {
        self.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Notify { kind, model_id, .. } => {
                    Some((kind.as_wire().to_string(), model_id))
                }
                _ => None,
            })
            .collect()
    }
}

/// Starts collecting what `cp` writes to an already-bound `listener`, the
/// same wire `tunneld` reads in production. Free-standing, rather than only a
/// `TestCp` method, so a test that must build a bare `Arc<Cp>` — through
/// `Cp::new`, for a real adapter socket and singleton claim, neither of which
/// `CpBuilder::open` gives — can still assert on what actually crossed the
/// link instead of only on what its outbox queued.
pub fn collect(cp: Arc<Cp>, listener: UnixListener) -> CollectedLink {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let into_thread = sent.clone();
    let peer = Arc::new(Mutex::new(None));
    let accepted_peer = peer.clone();
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        *accepted_peer.lock().expect("collector peer") = stream.try_clone().ok();
        let reader = std::io::BufReader::new(stream);
        for line in std::io::BufRead::lines(reader) {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<CpToTun>(&line) else {
                continue;
            };
            into_thread.lock().expect("sent").push(msg);
        }
    });
    CollectedLink {
        cp,
        sent,
        peer,
        dial_started: Arc::new(AtomicBool::new(false)),
    }
}

impl TestCp {
    /// Three test files define their own `register_running` free functions
    /// with other signatures. Use this method in new tests.
    pub fn register_running(&self, model_id: &str) -> String {
        self.register_in(model_id, crate::registry::ResidentState::Running)
    }

    /// A resident in a state a removal will accept. `forget` refuses a running
    /// one by *returning a refusal word* rather than an error, so a
    /// test that only unwraps the result reads the refusal as success.
    pub fn register_stopped(&self, model_id: &str) -> String {
        self.register_in(model_id, crate::registry::ResidentState::Stopped)
    }

    fn register_in(&self, model_id: &str, state: crate::registry::ResidentState) -> String {
        let path = self.dir.path().join("registry.json");
        register_resident_at(&path, model_id, state);
        model_id.to_string()
    }

    /// The activity map as it would be published, composed through the same
    /// function publication uses. A helper that composed the map another way
    /// would pass while the real path dropped the context readings.
    pub fn published_activity(&self) -> proto::payload::Activity {
        // The link already attached, never a second one: `collect_link` binds
        // the socket, and a second bind fails with `AddrInUse`.
        let link = self.link();
        let path = self.dir.path().join("registry.json");
        let registry = crate::registry::Registry::load_or_create(&path).expect("registry");
        let map = registry.models_body();
        // `publish_models_if_changed` is where the readings are merged.
        // `forget_published_models` runs first so a map identical to the last
        // one is still published. Otherwise a second call in one test
        // publishes nothing and returns an empty map.
        self.forget_published_models();
        self.publish_models_if_changed(map).expect("publish");
        let bodies = link.bodies(proto::payload::MODELS);
        let last = bodies
            .last()
            .cloned()
            .unwrap_or(serde_json::json!({"models": []}));
        serde_json::from_value(last).expect("an activity map")
    }

    /// One found-process scan, as the reconcile thread runs after its sweep.
    /// Returns whether the list changed.
    pub fn refresh_found_processes(&self) -> bool {
        self.cp.refresh_found_processes()
    }

    /// Publishes the activity map the way an approval landing does, through
    /// that composition site rather than the heartbeat's.
    pub fn publish_models_now(&self) {
        self.cp.publish_models_now();
    }

    /// The collecting link, attached on first call and handed back thereafter.
    ///
    /// Idempotent because the socket can be bound only once: a second bind
    /// fails with `AddrInUse`. Binding does not make the daemon dial. Dialing
    /// starts on first use, see `CollectedLink::dial_started`.
    pub fn collect_link(&self) -> CollectedLink {
        if let Some(link) = self.link.lock().expect("link").clone() {
            return link;
        }
        let listener =
            UnixListener::bind(&self.cfg.tunnel_socket).expect("bind the collecting link");
        let link = collect(self.cp.clone(), listener);
        *self.link.lock().expect("link") = Some(link.clone());
        link
    }

    fn link(&self) -> CollectedLink {
        self.link
            .lock()
            .expect("link")
            .clone()
            .expect("call collect_link() before asserting on what was sent")
    }

    /// Every message the daemon wrote to the link. Panics if no collector was
    /// installed, because an empty vector would read as "nothing was sent"
    /// rather than "no collector was attached".
    pub fn sent(&self) -> Vec<CpToTun> {
        self.link().sent()
    }

    /// Published bodies of one frame kind, oldest first.
    pub fn bodies(&self, kind: &str) -> Vec<serde_json::Value> {
        self.link().bodies(kind)
    }

    /// Published records of one `tunel` subtype, oldest first.
    pub fn records(&self, subtype: &str) -> Vec<serde_json::Value> {
        self.link().records(subtype)
    }

    /// `(kind, model_id)` for every push notification queued, oldest first.
    pub fn notifications(&self) -> Vec<(String, Option<String>)> {
        self.link().notifications()
    }

    /// Delivers one inbound message as if it had just arrived over the link,
    /// for a test that drives the control plane without a real tunnel.
    pub fn deliver(&self, msg: TunToCp) -> anyhow::Result<()> {
        self.cp.deliver_inbound(msg)
    }

    /// Runs the tunnel dial loop on the calling thread, standing in for
    /// `tunneld`'s side of the link. Blocks until the control plane stops, so
    /// a caller spawns this on its own thread.
    pub fn run_link(&self) {
        crate::daemon::link::run_link(&self.cp);
    }

    /// Runs the adapter accept loop on the calling thread, so a resident's
    /// shim can connect to a real adapter socket. Blocks until the control plane
    /// stops, so a caller spawns this on its own thread. A `TestCp` is built
    /// through `CpBuilder::open`, which binds no adapter socket, so here this
    /// serves nothing. The free [`serve_adapter`] on a control plane from
    /// [`CpBuilder::bind`] serves a real one.
    pub fn serve_adapter(&self) -> anyhow::Result<()> {
        self.cp.clone().serve_adapter()
    }

    /// Waits for every inbound worker spawned so far to finish. See the free
    /// [`wait_for_inbound_workers`]. Without this wait, an assertion after a
    /// direct delivery passes or fails on timing rather than on what the worker did.
    pub fn wait_for_inbound_workers(&self) -> bool {
        wait_for_inbound_workers(&self.cp)
    }

    /// The daemon's state now — the line a failing wait prints, and what a
    /// quiescence assertion reads: `assert!(cp.state().idle(), "{}", cp.state())`.
    pub fn state(&self) -> DaemonState {
        let collected = self
            .link
            .lock()
            .expect("link")
            .as_ref()
            .map(|link| link.sent.lock().expect("sent").len() as u64);
        DaemonState::of(&self.cp, collected)
    }

    #[track_caller]
    pub fn wait<T>(&self, what: &str, probe: impl FnMut() -> Result<Option<T>, String>) -> T {
        match proto::testing::try_wait(what, probe) {
            Ok(value) => value,
            Err(failure) => panic!("{failure}\n{}", self.state()),
        }
    }

    /// Registers a shim connection directly, without a real resident behind
    /// it, for a test that wants to drive one by hand.
    pub fn connect_shim(&self, model_id: &str) -> UnixStream {
        self.cp.connect_shim(model_id)
    }

    /// A shim connection that gives up on a write after `write_timeout`, for a
    /// test about a harness that has stopped reading its socket.
    pub fn connect_stalled_shim(&self, model_id: &str, write_timeout: Duration) -> UnixStream {
        self.cp.connect_stalled_shim(model_id, write_timeout)
    }

    /// Delivers Noise-authenticated chat over the live shim.
    pub fn send_to_resident(&self, model_id: &str, text: &str) -> anyhow::Result<()> {
        self.cp.send_to_resident(model_id, text)
    }

    /// Annotates an unverified connection claim only when the record remains
    /// `Starting` and its unit is positively gone.
    pub fn note_refused_connection(&self, model_id: &str) {
        self.cp.note_refused_connection(model_id);
    }

    /// Records one harness record as if a resident had just produced it,
    /// without a real harness behind it.
    pub fn record_trace(&self, model_id: &str, record: serde_json::Value) -> anyhow::Result<()> {
        self.cp.record_trace(model_id, record)
    }

    /// Records a control-plane bookkeeping record without `record_trace`'s
    /// escalation to a kill on failure. See `Cp::record_marker`'s own doc
    /// comment. Valid only on a bound `Cp`. A `TestCp` is always built with
    /// `Cp::open` (unbound), so calling this fails that method's
    /// `debug_assert!`. It exists for symmetry with the free [`record_marker`].
    pub fn record_marker(&self, model_id: &str, record: serde_json::Value) -> anyhow::Result<()> {
        self.cp.record_marker(model_id, record)
    }

    /// Publishes the activity map if it differs from the last one published,
    /// for a test asserting on the deduplication itself.
    ///
    /// Takes the map as [`proto::payload::Activity`], which is what the
    /// daemon's own publishers hold: a test that could hand this loose JSON
    /// could assert deduplication over a body no path can produce.
    pub fn publish_models_if_changed(&self, map: proto::payload::Activity) -> anyhow::Result<bool> {
        self.cp.publish_models_if_changed(map)
    }

    /// Clears the last published activity map, so the next map is published
    /// even when unchanged, as on a fresh link whose tunnel has no prior state.
    pub fn forget_published_models(&self) {
        self.cp.forget_published_models();
    }

    /// Moves every pending approval's stamp into the past, so an expiry can
    /// be exercised without waiting one out.
    pub fn age_pending_approvals(&self, by: Duration) {
        self.cp.age_pending_approvals(by);
    }

    /// Registers a pending request as if the resident's harness had just
    /// asked it.
    pub fn on_approval_requested(
        &self,
        model_id: String,
        request: ApprovalRequest,
    ) -> anyhow::Result<()> {
        self.cp.on_approval_requested(model_id, request)
    }

    /// Answers a pending request, reporting whether it was answered.
    pub fn resolve_approval(
        &self,
        model_id: &str,
        request_id: &str,
        decision: Decision,
        by: Answered,
    ) -> Resolution {
        self.cp.resolve_approval(model_id, request_id, decision, by)
    }

    /// Expires every pending request older than the expiry window.
    pub fn sweep_expired_approvals(&self) {
        self.cp.sweep_expired_approvals();
    }

    /// Drops a resident's pending requests, for a resident confirmed down.
    pub fn drop_pending_approvals(&self, model_id: &str) {
        self.cp.drop_pending_approvals(model_id);
    }

    pub fn pending_approval_counts(&self) -> HashMap<String, usize> {
        self.cp.pending_approval_counts()
    }

    /// Sets a resident's session id directly, without a real `claude --resume`
    /// line to parse it from.
    pub fn set_session(&self, model_id: &str, sid: &str) -> anyhow::Result<()> {
        self.cp.set_session(model_id, sid)
    }

    /// One reconciliation pass over the registry, for a test that drives the
    /// pass instead of waiting out its loop.
    pub fn reconcile_once(&self) {
        self.cp.reconcile_once();
    }

    /// The drain half of `reconcile_loop`'s own pass. See the free-standing
    /// [`drain_marks_once`] for why this is separate from `reconcile_once`.
    /// The drain writes only on a bound `Cp`, and a `TestCp` (`Cp::open`) is
    /// unbound, so on a `TestCp` this writes nothing. It exists for symmetry.
    pub fn drain_marks_once(&self) {
        self.cp.drain_marks_once();
    }

    /// Lists a device-supplied directory the way a `browse` frame does.
    pub fn list_dir(&self, requested: &str) -> anyhow::Result<Listing> {
        self.cp.list_dir(requested).map_err(|(_, error)| error)
    }

    /// Starts a resident without a prompt, recording the conventional mandate
    /// path the way a `launch` frame does.
    pub fn launch_from_wire(&self, requested: &str, create: bool) -> anyhow::Result<String> {
        self.cp.launch_from_wire(requested, create)
    }

    /// Relaunches a stopped session the way a `resume` frame does.
    pub fn resume_resident(
        &self,
        model_id: &str,
        prompt: Option<String>,
    ) -> anyhow::Result<&'static str> {
        self.cp.resume_resident(model_id, prompt)
    }

    /// Hands the daemon a shim message through the handler a real connection
    /// reaches, never past it. A test that called past `on_shim_message` would
    /// pass while an adapter message was decoded but never dispatched to its
    /// handler.
    pub fn deliver_shim_message(&self, msg: crate::adapter::ShimToCp) -> anyhow::Result<()> {
        self.cp.deliver_shim_message(msg)
    }

    /// Rewinds every pending compact's stamp, then sweeps — the two halves of
    /// exercising a deadline in a daemon with no injectable clock. Mirrors how
    /// `APPROVAL_EXPIRY` is tested.
    pub fn expire_pending_compacts(&self, by: std::time::Duration) {
        self.cp.age_pending_compacts(by);
        self.cp.sweep_expired_compacts();
    }

    pub fn last_compact_ack(&self) -> Option<proto::payload::CompactAck> {
        let bodies = self.link().bodies(proto::payload::COMPACT_ACK);
        bodies
            .last()
            .map(|b| serde_json::from_value(b.clone()).expect("a compact ack"))
    }

    /// Rewinds every pending model switch's stamp, then sweeps — the two halves
    /// of exercising a deadline in a daemon with no injectable clock. Mirrors
    /// `expire_pending_compacts`, for the same reason.
    pub fn expire_pending_harness_models(&self, by: std::time::Duration) {
        self.cp.age_pending_harness_models(by);
        self.cp.sweep_expired_harness_models();
    }

    pub fn last_harness_model_ack(&self) -> Option<proto::payload::HarnessModelAck> {
        let bodies = self.link().bodies(proto::payload::HARNESS_MODEL_ACK);
        bodies
            .last()
            .map(|b| serde_json::from_value(b.clone()).expect("a harness model ack"))
    }

    pub fn forget_resident(&self, model_id: &str) -> anyhow::Result<&'static str> {
        self.cp.forget_resident(model_id)
    }
}

/// The row bypasses admission, so a test can build a registry larger than the
/// admission ceiling. Production reservations still pass the quota checks.
pub fn register_resident_at(
    registry_path: &Path,
    model_id: &str,
    state: crate::registry::ResidentState,
) {
    register_resident_with(registry_path, model_id, state, |_| {});
}

/// [`register_resident_at`], with the resident working in `dir`, for a test
/// whose session must have files.
pub fn register_resident_in(
    registry_path: &Path,
    model_id: &str,
    state: crate::registry::ResidentState,
    dir: &Path,
) {
    register_resident_with(registry_path, model_id, state, |record| {
        record.dir = dir.to_path_buf();
        record.mandate_path = dir.join("m.md");
    });
}

/// This is the one integration-test field list. Tests whose records differ in
/// one named way edit that field rather than carrying another complete record
/// literal that can silently drift from the others.
pub fn register_resident_with(
    registry_path: &Path,
    model_id: &str,
    state: crate::registry::ResidentState,
    edit: impl FnOnce(&mut crate::registry::ResidentRecord),
) {
    let mut registry = crate::registry::Registry::load_or_create(registry_path).expect("registry");
    let dir = std::path::PathBuf::from(format!("/nonexistent/{model_id}"));
    let mut record = crate::registry::ResidentRecord {
        model_id: model_id.to_string(),
        unit: crate::launcher::unit_for(model_id),
        mandate_path: dir.join("m.md"),
        dir,
        session_id: None,
        state,
        last_trace_ts: proto::frame::now_ms(),
        disk_bytes: 0,
        reason: None,
        created_at: proto::frame::now_ms(),
        state_since: proto::frame::now_ms(),
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: proto::harness::Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: String::new(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    };
    edit(&mut record);
    registry.insert(record).expect("insert");
}

/// Inserts the trace-marker fixture used by alerts, refusals, and vocabulary
/// tests: a named session with the legacy zero trace stamp.
pub fn register_resident_with_session(
    registry_path: &Path,
    model_id: &str,
    state: crate::registry::ResidentState,
) {
    register_resident_with(registry_path, model_id, state, |record| {
        record.mandate_path = record.dir.join("mandate.md");
        record.session_id = Some(format!("sess-{model_id}"));
        record.last_trace_ts = 0;
    });
}

/// Points the usage check somewhere of a test's own — never the operator's
/// `~/.codex`, whose configuration the Codex argv reads.
pub fn configure_usage_probe(cp: &Cp, f: impl FnOnce(&mut crate::usage::UsageProbeConfig)) {
    cp.usage.configure_probe(f);
}

/// Builds the launch picker's offers again, from the usage check's current
/// configuration (so call [`configure_usage_probe`] first, to keep Codex off
/// the operator's own `~/.codex`) and `ollama`. The recents are re-read from
/// the store directory, and the offers each row last answered are cleared.
pub fn configure_launch_models(cp: &Cp, ollama: crate::launch_models::OllamaSource) {
    cp.rebuild_launch_models_for_test(ollama);
}

/// Holds the next write of the recent models' file; see
/// [`crate::launch_models::recents::RecentModels::hold_next_write`].
pub fn hold_next_recents_write(cp: &Cp) -> crate::launch_models::recents::WriteHold {
    cp.usage.launch_models().recents().hold_next_write()
}

/// Injects the clock a usage check reads its deadline and cache age from, so
/// a test can move it past a deadline instead of waiting one out.
pub fn set_usage_clock(cp: &Cp, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
    cp.test_hooks.set_usage_clock(clock);
}

/// Makes the next usage check's thread panic before it asks anything.
pub fn panic_next_usage_check(cp: &Cp) {
    cp.test_hooks.set_usage_panic_next();
}

/// Whether a usage check is marked as in flight. A later request joins that
/// check rather than starting another. Also `true` while a panic is pending.
pub fn usage_check_pending(cp: &Cp) -> bool {
    cp.test_hooks.usage_panic_pending() || cp.usage.usage_waiters().running
}

/// The fixed sentences the control plane sends that the app maps to its own
/// words, grouped by where the app shows them. `tests/phone_sentences.rs`
/// writes them to a file the app's tests compare their tables against, so a
/// sentence changed or added here fails there instead of reaching a device
/// as raw prose.
pub fn phone_sentences() -> serde_json::Value {
    use crate::daemon::launch_refusal as l;
    use crate::resident_slice as slice;
    serde_json::json!({
        "compact_delivery_failure": crate::daemon::COMPACT_DELIVERY_FAILED,
        "launch_refusals": [
            l::NO_FOLDER,
            l::NOT_A_COORDINATOR,
            l::NOT_SET_UP,
            l::OUTSIDE,
            l::UNUSABLE,
            l::MISSING,
            l::NOT_CREATED,
            l::NOT_A_FOLDER,
            l::NAME_TAKEN,
            l::NAME_TOO_LONG,
            l::FAILED,
            l::BUSY,
            l::BAD_PROVIDER,
            l::SANDBOX,
            l::NO_MODEL,
            slice::UNAVAILABLE_REASON,
            slice::DISK_EMERGENCY_REASON,
            slice::DISK_UNAVAILABLE_REASON,
        ],
        "row_reasons": crate::lifecycle::ROW_REASONS,
        "chat_undelivered": [
            crate::daemon::CHAT_NOT_CONNECTED,
            crate::daemon::CHAT_BUSY,
            crate::daemon::native_ops::NATIVE_INPUT_STALE,
        ],
        "listing_errors": [
            crate::read::OUTSIDE_SESSION,
            crate::read::NOTHING_THERE,
            crate::read::DIRECTORY_UNREADABLE,
            crate::daemon::SESSION_DIRECTORY_UNREADABLE,
        ],
        "sandbox": l::SANDBOX,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::MAX_INBOUND_WORKERS;

    fn panic_text(f: impl FnOnce()) -> String {
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_err();
        payload
            .downcast_ref::<String>()
            .cloned()
            .expect("a message")
    }

    #[test]
    fn a_wait_on_an_idle_daemon_says_waiting_longer_cannot_help() {
        let cp = CpBuilder::new_temp();
        cp.register_running("idle-one");
        let failure = panic_text(|| cp.wait::<()>("a record that never appears", || Ok(None)));
        assert!(
            failure.contains("timed out waiting for a record that never appears"),
            "{failure}"
        );
        assert!(
            failure.contains("idle-one: running, shim not connected"),
            "{failure}"
        );
        assert!(
            failure.contains("daemon idle: the condition is false; waiting longer cannot help"),
            "{failure}"
        );
    }

    #[test]
    fn a_busy_daemon_is_not_called_idle_and_the_barrier_says_so() {
        let cp = CpBuilder::new_temp();
        let held = hold_all_worker_slots(&cp);
        let start = Instant::now();
        assert!(!cp.wait_for_inbound_workers());
        assert!(start.elapsed() >= proto::testing::WAIT);
        let line = cp.state().to_string();
        assert!(!cp.state().idle(), "{line}");
        assert!(
            line.contains(&format!("{MAX_INBOUND_WORKERS} inbound workers running")),
            "{line}"
        );
        assert!(!line.contains("waiting longer cannot help"), "{line}");
        drop(held);
        assert!(cp.wait_for_inbound_workers());
        assert!(cp.state().idle(), "{}", cp.state());
    }

    #[test]
    fn the_state_never_queues_behind_a_held_registry() {
        let cp = CpBuilder::new_temp();
        let _held = hold_registry_lock(&cp.cp);
        let line = cp.state().to_string();
        assert!(
            line.contains("registry: held by another transaction"),
            "{line}"
        );
    }
}

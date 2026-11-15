//! Bounded, durable independent-resident launches requested over the private
//! shim MCP relay. These operations never enter the phone approval broker.

use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use proto::harness::Harness;
use proto::payload::{ExecutionKind, ResidentCapabilities, ResidentOrigin};

use super::shims::ShimWrite;
use crate::adapter::{CpToShim, McpRequest, McpResponse};
use crate::grant::{AuthorityPolicy, ChildAuthorityBaseline};
use crate::launcher::{LaunchSpec, Liveness};
use crate::lifecycle;
use crate::registry::{
    normalize_resident_name, AuthorityEvidence, ResidentExecution, ResidentRecord, ResidentState,
};
use crate::spawn::{
    BoundKind, BoundRefusalEvent, BoundRefusalKey, LaunchPhase, LifecycleGeneration, SpawnRequest,
    SpawnResult, SpawnState, SpawnStore,
};

/// Maximum simultaneously live independent resident records, including
/// children whose operation has reserved the registry row but not launched,
/// at which an MCP spawn is refused. Native rows are not counted, and an
/// operator launch is never refused by it.
pub const MAX_GLOBAL_RUNNING_RESIDENTS: usize = 16;
/// Maximum active independent records in one operator-launched delegation tree.
pub const MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS: usize = 8;
/// Sum of configured `MemoryMax` ceilings across an independent tree.
pub const INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET: u64 = 32 * 1024 * 1024 * 1024;
/// Maximum durable MCP spawn requests waiting to enter one of the workers.
pub const MAX_QUEUED_SPAWNS: usize = 32;
/// Top-level residents have depth zero.
pub const MAX_INDEPENDENT_DELEGATION_DEPTH: usize = 4;
/// Global bounded worker count; per-parent scheduling permits one active job.
pub const MAX_SPAWN_WORKERS: usize = 4;

#[derive(Default)]
pub(super) struct SpawnRuntime {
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

#[derive(Clone)]
struct ParentSnapshot {
    record: ResidentRecord,
    effective: AuthorityPolicy,
}

pub(super) fn handle_mcp_request(
    cp: &Arc<super::Cp>,
    model_id: &str,
    epoch: Option<u64>,
    request_id: &str,
    request: McpRequest,
) {
    if super::coordinator::handle_request(cp, model_id, epoch, request_id, request.clone()) {
        return;
    }
    let response = match request {
        McpRequest::LaunchResident {
            name,
            harness,
            dir,
            prompt,
        } if launch_resident_enabled_for(cp, model_id) => {
            cp.request_spawn(model_id, &name, harness, &dir, &prompt)
        }
        McpRequest::LaunchResident { .. } => McpResponse::Unsupported {
            detail: "resident launch delegation is disabled until model-selected zero-card compatibility is established".into(),
        },
        McpRequest::OperationStatus { operation_id } => {
            cp.spawn_operation_status(model_id, &operation_id)
        }
        McpRequest::RequestAccess { path, reason } => cp.request_access(model_id, &path, &reason),
        McpRequest::ListTools
        | McpRequest::ListResidents
        | McpRequest::SendMessage { .. }
        | McpRequest::ReplyMessage { .. } => McpResponse::Unsupported {
            detail: "this resident MCP operation is not enabled yet".into(),
        },
    };
    let message = CpToShim::McpResponse {
        request_id: request_id.to_owned(),
        response,
    };
    if !matches!(
        cp.shims.send(model_id, &message),
        super::shims::ShimWrite::Sent
    ) {
        tracing::debug!(
            model_id,
            request_id,
            "a resident MCP response lost its shim connection"
        );
    }
}

pub(super) fn launch_resident_enabled_for(cp: &super::Cp, model_id: &str) -> bool {
    // Transport/tool discovery is not evidence of a model-selected, zero-card
    // launch. Both harnesses remain subject to the separate delegation gate.
    if !cp.mcp_launch_resident_enabled() {
        return false;
    }
    let harness = cp
        .registry
        .with(|registry| Ok(registry.get(model_id).map(|r| r.harness)))
        .ok()
        .flatten();
    match harness {
        Some(Harness::Codex) => cp.mcp_launch_resident_enabled(),
        Some(Harness::ClaudeCode) => *cp
            .claude_mcp_compatible
            .get_or_init(|| crate::mcp::claude_mcp_supported(cp.harness_bin(Harness::ClaudeCode))),
        None => false,
    }
}

impl super::Cp {
    fn spawn_store(&self) -> anyhow::Result<&std::sync::Mutex<SpawnStore>> {
        self.spawn_store.as_ref().ok_or_else(|| {
            anyhow::anyhow!("resident MCP operations require the running control-plane daemon")
        })
    }

    fn spawn_operation_status(&self, owner_id: &str, operation_id: &str) -> McpResponse {
        self.spawn_operation_status_at(owner_id, operation_id, proto::frame::now_ms())
    }

    fn spawn_operation_status_at(
        &self,
        owner_id: &str,
        operation_id: &str,
        now_ms: u64,
    ) -> McpResponse {
        let operation = self
            .spawn_store()
            .ok()
            .and_then(|store| store.lock().ok()?.get(operation_id));
        if let Some(operation) = operation.filter(|operation| operation.parent_id == owner_id) {
            return McpResponse::OperationStatus {
                operation_id: operation.operation_id,
                state: serde_json::to_value(operation.state).unwrap_or(serde_json::Value::Null),
            };
        }
        let grant = self
            .grant_store
            .as_ref()
            .and_then(|store| store.lock().ok()?.get(operation_id).cloned());
        if let Some(operation) = grant.filter(|operation| operation.owner_id == owner_id) {
            let detail = if operation.phase == crate::grant::GrantPhase::AwaitingRegistration {
                match operation.awaiting_registration_since_ms {
                    Some(since)
                        if now_ms.saturating_sub(since)
                            < crate::grant::GRANT_OUTCOME_DEADLINE_MS =>
                    {
                        "awaiting owner registration"
                    }
                    _ => "authority outcome unknown",
                }
            } else {
                "write access reconfiguration"
            };
            return McpResponse::OperationStatus {
                operation_id: operation.id,
                state: serde_json::json!({
                    "phase": operation.phase,
                    "resolution": operation.resolution,
                    "detail": detail
                }),
            };
        }
        if self
            .approvals
            .has_write_grant_operation(owner_id, operation_id)
        {
            return McpResponse::OperationStatus {
                operation_id: operation_id.to_owned(),
                state: serde_json::json!({"phase":"awaiting-approval"}),
            };
        }
        McpResponse::Unsupported {
            detail: "that operation is not available to this resident".into(),
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn operation_status_for_test(
        &self,
        owner_id: &str,
        operation_id: &str,
    ) -> McpResponse {
        self.spawn_operation_status(owner_id, operation_id)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn operation_status_at_for_test(
        &self,
        owner_id: &str,
        operation_id: &str,
        now_ms: u64,
    ) -> McpResponse {
        self.spawn_operation_status_at(owner_id, operation_id, now_ms)
    }

    pub(crate) fn request_access(
        &self,
        owner_id: &str,
        raw_path: &str,
        reason: &str,
    ) -> McpResponse {
        let result = (|| -> anyhow::Result<McpResponse> {
            if !crate::adapter::valid_request_access_reason(reason) {
                anyhow::bail!("request_access needs a concise reason");
            }
            let parent = self.current_parent(owner_id)?;
            self.require_live_parent(&parent)?;
            let record = &parent.record;
            if record.state != ResidentState::Running
                || record.session_id.as_deref().is_none_or(str::is_empty)
            {
                anyhow::bail!("access requests require a running, resumable resident session");
            }
            let effective = record
                .execution
                .authority
                .effective
                .as_ref()
                .filter(|_| record.execution.authority.can_delegate())
                .ok_or_else(|| anyhow::anyhow!("the current registered authority is unknown"))?;
            let requested = crate::grant::canonical_path(Path::new(raw_path))?;
            let (workspaces, session_id) = self.registry.with(|registry| {
                let workspaces = crate::grant::classification_workspaces(
                    owner_id,
                    registry
                        .list()
                        .into_iter()
                        .map(|row| crate::grant::RegisteredWorkspace {
                            resident_id: row.model_id.clone(),
                            root: row.dir.clone(),
                        }),
                );
                Ok((
                    workspaces,
                    registry
                        .get(owner_id)
                        .and_then(|row| row.session_id.clone()),
                ))
            })?;
            if session_id != record.session_id {
                anyhow::bail!("resident session changed during access request validation");
            }
            let classification =
                effective.classify_grant_root(&requested, &self.home, &workspaces)?;
            if classification.already_authorized {
                return Ok(McpResponse::AlreadyAuthorized {
                    detail: "the requested path is already writable".into(),
                });
            }
            if classification.refusal.is_some() {
                return Ok(McpResponse::Refused {
                    reason: crate::adapter::RequestAccessRefusalReason::PermanentExclusion,
                    detail: "this path is permanently excluded".into(),
                });
            }
            let replacement_generation = super::new_authority_generation();
            let draft = crate::grant::GrantOperation::new(
                owner_id.to_owned(),
                record
                    .execution
                    .authority
                    .effective_generation
                    .clone()
                    .unwrap_or_default(),
                classification.requested_root.clone(),
                effective.revision.clone(),
                effective.clone(),
                classification.readonly_pins.clone(),
                record.harness,
                replacement_generation,
            )
            .map_err(|error| anyhow::anyhow!("write grant is not supported: {error}"))?;
            let operation_id = draft.id.clone();
            let session_id = session_id.expect("checked as resumable");
            let binding = crate::pending::PendingWriteGrant {
                operation_id: operation_id.clone(),
                owner_id: owner_id.to_owned(),
                owner_generation: record
                    .execution
                    .authority
                    .effective_generation
                    .clone()
                    .unwrap_or_default(),
                requested_root: classification.requested_root.clone(),
                effective_revision: effective.revision.clone(),
                desired_revision: draft.desired_revision.clone(),
                approved_readonly_pins: classification.readonly_pins.clone(),
                permanent_exclusions: draft.desired_policy.permanent_exclusions.clone(),
                warnings: classification.warnings.clone(),
                harness: record.harness,
                resumable_session: session_id.clone(),
            };
            match self
                .approvals
                .existing_write_grant(owner_id, &binding, proto::frame::now_ms())
            {
                super::approvals::ExistingWriteGrant::Reuse(existing) => {
                    return Ok(McpResponse::Pending {
                        operation_id: existing,
                    });
                }
                super::approvals::ExistingWriteGrant::BindingConflict => {
                    return Ok(McpResponse::Refused {
                        reason: crate::adapter::RequestAccessRefusalReason::ExistingRequestBindingChanged,
                        detail: "an existing request for this path is bound to a different live session or authority".into(),
                    });
                }
                super::approvals::ExistingWriteGrant::None => {}
                super::approvals::ExistingWriteGrant::ExpiredRemoved => {
                    self.save_pending_checked()?;
                }
            }
            let card = crate::approval::ApprovalCard::WriteGrant {
                operation_id: operation_id.clone(),
                owner_id: owner_id.to_owned(),
                owner_generation: record.execution.authority.effective_generation.clone().unwrap_or_default(),
                reason: reason.trim().to_owned(),
                requested_root: classification.requested_root.to_string_lossy().into_owned(),
                effective_revision: effective.revision.clone(),
                desired_revision: draft.desired_revision.clone(),
                approved_readonly_pins: classification.readonly_pins.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
                permanent_exclusions: draft.desired_policy.permanent_exclusions.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
                warnings: classification.warnings,
                harness: record.harness,
                resumable_session: session_id,
                owner_scope: "independent-resident unit".into(),
                consequence: "The resident unit will stop and restart with this exact path writable; interrupted work must be reevaluated.".into(),
            };
            let request_id = format!("grant-{}", operation_id);
            let request = crate::approval::ApprovalRequest {
                request_id: request_id.clone(),
                tool_use_id: None,
                tool_name: "request_access".into(),
                display_name: "Write access request".into(),
                description: Some(reason.trim().to_owned()),
                reason: Some("resident-requested-access".into()),
                card,
                suggestions: Vec::new(),
                input: serde_json::json!({"path": classification.requested_root}),
            };
            if let Err(error) = self.on_write_grant_requested(
                owner_id.to_owned(),
                operation_id.clone(),
                binding,
                request,
            ) {
                if error
                    .downcast_ref::<super::approvals::PendingWriteGrantCapacity>()
                    .is_some()
                {
                    return Ok(McpResponse::Refused {
                        reason: crate::adapter::RequestAccessRefusalReason::PendingGrantCapacity,
                        detail: "too many write-access requests are already awaiting approval"
                            .into(),
                    });
                }
                return Err(error);
            }
            Ok(McpResponse::Pending { operation_id })
        })();
        match result {
            Ok(response) => response,
            Err(error) => McpResponse::Unsupported {
                detail: error.to_string(),
            },
        }
    }

    fn request_spawn(
        self: &Arc<Self>,
        parent_id: &str,
        name: &str,
        harness: Harness,
        requested_dir: &str,
        prompt: &str,
    ) -> McpResponse {
        let _admission = self.spawn_admission.lock().expect("spawn admission");
        let result = (|| -> anyhow::Result<SpawnRequest> {
            self.ensure_resident_launch_allowed()?;
            let parent = self
                .current_parent(parent_id)
                .context("only a current independent resident can launch a child")?;
            self.require_live_parent(&parent)?;
            let normalized_name = normalize_resident_name(name)?.as_str().to_owned();
            let child_dir = canonical_child_directory(&parent.record.dir, requested_dir)?;
            self.ensure_harness_available(harness)?;
            let operation = SpawnRequest::new(
                parent_id,
                LifecycleGeneration {
                    state: parent.record.state,
                    state_since: parent.record.state_since,
                },
                parent.effective.revision.clone(),
                &normalized_name,
                harness,
                child_dir.clone(),
                prompt,
            )?;
            let store = self.spawn_store()?.lock().expect("spawn store");
            if let Some(existing) = store.get(&operation.operation_id) {
                return Ok(existing);
            }
            let queued = store
                .all()
                .iter()
                .filter(|entry| matches!(entry.state, SpawnState::Queued))
                .count();
            if queued_spawn_limit_reached(queued) {
                drop(store);
                self.note_bound_refusal(&parent, BoundKind::QueuedSpawns);
                anyhow::bail!("the resident spawn queue is full");
            }
            if store.all().iter().any(|entry| {
                entry.name == normalized_name && !matches!(entry.state, SpawnState::Terminal { .. })
            }) {
                anyhow::bail!(
                    "resident name '{normalized_name}' is already reserved by a queued launch"
                );
            }
            drop(store);

            let candidate = self.child_launch_spec(
                "spawn-policy-check",
                &child_dir,
                harness,
                Some(prompt.to_owned()),
                &operation,
                &parent.effective,
            )?;
            self.require_child_policy(&candidate, &parent.effective)?;

            let memory_limit = self.memory_limit_bytes();
            let violation = self.registry.with(|registry| {
                if registry
                    .list()
                    .iter()
                    .any(|record| record.name == normalized_name)
                {
                    let holder = registry
                        .list()
                        .into_iter()
                        .find(|record| record.name == normalized_name)
                        .expect("the duplicate name was found");
                    anyhow::bail!(
                        "resident name '{}' is already used by {}",
                        normalized_name,
                        holder.model_id
                    );
                }
                let current = registry.get(parent_id).ok_or_else(|| {
                    anyhow::anyhow!("the parent resident is no longer registered")
                })?;
                if lifecycle_generation(current) != operation.lifecycle_generation
                    || current.execution.authority.effective_generation
                        != parent.record.execution.authority.effective_generation
                {
                    anyhow::bail!("the parent generation changed before reservation");
                }
                Ok(quota_violation(
                    registry.list(),
                    parent_id,
                    None,
                    memory_limit,
                    true,
                ))
            })?;
            if let Some(kind) = violation {
                self.note_bound_refusal(&parent, kind);
                anyhow::bail!("{}", bound_detail(kind));
            }

            let mut store = self.spawn_store()?.lock().expect("spawn store");
            store.insert_or_get(operation)
        })();

        match result {
            Ok(operation) => {
                let operation_id = operation.operation_id.clone();
                if matches!(
                    operation.state,
                    SpawnState::Queued | SpawnState::Executing { .. }
                ) {
                    self.schedule_spawn(operation);
                } else {
                    self.project_terminal_operation(&operation);
                }
                McpResponse::Pending { operation_id }
            }
            Err(error) => McpResponse::Unsupported {
                detail: error.to_string(),
            },
        }
    }

    fn current_parent(&self, parent_id: &str) -> anyhow::Result<ParentSnapshot> {
        let record = self
            .registry
            .with(|registry| Ok(registry.get(parent_id).cloned()))?
            .ok_or_else(|| anyhow::anyhow!("parent resident {parent_id} is not registered"))?;
        if record.execution.kind != ExecutionKind::Independent
            || record.execution.execution_owner_id != record.model_id
            || record.execution.authority_owner_id != record.model_id
        {
            anyhow::bail!("only an independent resident can own a launch operation");
        }
        if record.state != ResidentState::Running {
            anyhow::bail!("parent resident is not running");
        }
        let evidence = &record.execution.authority;
        if !evidence.can_delegate() {
            anyhow::bail!("the parent's current registered filesystem authority is unknown");
        }
        let effective = evidence
            .effective
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the parent's effective authority is unavailable"))?;
        Ok(ParentSnapshot { record, effective })
    }

    fn require_live_parent(&self, parent: &ParentSnapshot) -> anyhow::Result<()> {
        if !self.shims.is_connected(&parent.record.model_id) {
            anyhow::bail!("the parent resident is disconnected");
        }
        match self.launcher.liveness(&parent.record.unit) {
            Liveness::Alive => Ok(()),
            Liveness::Gone => anyhow::bail!("the parent resident is no longer live"),
            Liveness::Unknown(reason) => {
                anyhow::bail!("the parent resident's liveness is unknown: {reason}")
            }
        }
    }

    fn ensure_harness_available(&self, harness: Harness) -> anyhow::Result<()> {
        let binary = self.harness_bin(harness);
        let available = if binary.contains('/') {
            Path::new(binary).is_file()
        } else {
            std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|directory| directory.join(binary).is_file())
            })
        };
        if !available {
            anyhow::bail!("the requested harness adapter is not installed");
        }
        Ok(())
    }

    fn child_launch_spec(
        &self,
        model_id: &str,
        dir: &Path,
        harness: Harness,
        prompt: Option<String>,
        operation: &SpawnRequest,
        parent_policy: &AuthorityPolicy,
    ) -> anyhow::Result<LaunchSpec> {
        let policy = self.baseline_authority_policy(dir, harness)?;
        let generation = authority_generation_for(operation);
        let spec = self.launch_spec_for(
            model_id,
            dir,
            harness,
            super::LaunchOptions {
                prompt,
                resume: None,
                harness_model: None,
                // A child starts on the harness's own backend, whoever
                // serves its parent: nothing on a spawn names a provider.
                provider: None,
                authority_generation: Some(generation),
                authority_policy: Some(policy),
            },
        );
        self.require_child_policy(&spec, parent_policy)?;
        Ok(spec)
    }

    fn require_child_policy(
        &self,
        spec: &LaunchSpec,
        parent: &AuthorityPolicy,
    ) -> anyhow::Result<()> {
        let baseline = ChildAuthorityBaseline::from_launch_spec(spec)?;
        let candidate = spec
            .authority_policy
            .as_ref()
            .context("child launch has no compiled filesystem policy")?
            .with_resolved_sandbox(parent.sandbox.clone())?;
        if !candidate.is_child_policy_subset_of(parent, &baseline) {
            anyhow::bail!(
                "the child filesystem authority is not a subset of the parent's current authority"
            );
        }
        if spec.dir.starts_with(Path::new("/var/lib/tunel-updated"))
            || spec.dir.starts_with(Path::new("/run/tunel-updated"))
        {
            anyhow::bail!("the child directory is in a permanent control-plane exclusion");
        }
        if parent
            .permanent_exclusions
            .iter()
            .any(|excluded| spec.dir.starts_with(excluded))
        {
            anyhow::bail!("the child directory is in a permanent control-plane exclusion");
        }
        if parent
            .readonly_pins
            .iter()
            .any(|pin| spec.dir.starts_with(pin))
        {
            anyhow::bail!("the child directory is inside a retained read-only authority pin");
        }
        Ok(())
    }

    fn memory_limit_bytes(&self) -> Option<u64> {
        parse_memory_max(&self.cfg.memory_max).ok()
    }

    fn note_bound_refusal(&self, parent: &ParentSnapshot, kind: BoundKind) {
        let generation = lifecycle_generation(&parent.record);
        let key = BoundRefusalKey {
            authority_owner: parent.record.model_id.clone(),
            lifecycle_generation: generation,
            bound_kind: kind,
        };
        let events = self
            .spawn_store()
            .ok()
            .and_then(|store| {
                store
                    .lock()
                    .ok()?
                    .record_bound_refusal(key, proto::frame::now_ms())
                    .ok()
            })
            .unwrap_or_default();
        for event in events {
            self.project_bound_refusal(&event);
        }
    }

    fn project_bound_refusal(&self, event: &BoundRefusalEvent) {
        let (parent_id, event_id, body) = match event {
            BoundRefusalEvent::Opened {
                event_id,
                key,
                opened_at_ms,
                count,
            } => (
                key.authority_owner.as_str(),
                event_id.as_str(),
                serde_json::json!({
                    "type":"tunel",
                    "subtype":"spawn_bound_refusal_opened",
                    "event_id":event_id,
                    "bound":format!("{:?}", key.bound_kind).to_ascii_lowercase(),
                    "opened_at_ms":opened_at_ms,
                    "count":count,
                }),
            ),
            BoundRefusalEvent::Closed {
                event_id,
                key,
                opened_at_ms,
                closed_at_ms,
                final_count,
            } => (
                key.authority_owner.as_str(),
                event_id.as_str(),
                serde_json::json!({
                    "type":"tunel",
                    "subtype":"spawn_bound_refusal_closed",
                    "event_id":event_id,
                    "bound":format!("{:?}", key.bound_kind).to_ascii_lowercase(),
                    "opened_at_ms":opened_at_ms,
                    "closed_at_ms":closed_at_ms,
                    "final_count":final_count,
                }),
            ),
        };
        let claimed = self.spawn_store().and_then(|store| {
            store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                .claim_bound_refusal_event(event_id)
        });
        if !matches!(claimed, Ok(true)) {
            return;
        }
        if !self.trace_has_event(parent_id, event_id) {
            if let Err(error) = self.record_marker(parent_id, body) {
                tracing::warn!(parent_id, event_id, error = %error, "a spawn bound fact could not be projected");
                if let Ok(store) = self.spawn_store() {
                    if let Ok(mut store) = store.lock() {
                        let _ = store.release_bound_refusal_event(event_id);
                    }
                }
                return;
            }
        }
        let acknowledged = self.spawn_store().and_then(|store| {
            store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                .acknowledge_bound_refusal_event(event_id)
        });
        if let Err(error) = acknowledged {
            tracing::warn!(event_id, error = %error, "could not acknowledge projected bound-refusal fact");
            if let Ok(store) = self.spawn_store() {
                if let Ok(mut store) = store.lock() {
                    let _ = store.release_bound_refusal_event(event_id);
                }
            }
        }
    }

    fn trace_has_event(&self, model_id: &str, event_id: &str) -> bool {
        self.store
            .range(&format!("trace/{model_id}"), 0, u64::MAX)
            .map(|frames| {
                frames.iter().any(|frame| {
                    frame
                        .body
                        .as_ref()
                        .and_then(|body| body.get("event_id"))
                        .and_then(serde_json::Value::as_str)
                        == Some(event_id)
                })
            })
            .unwrap_or(false)
    }

    fn project_terminal_operation(&self, operation: &SpawnRequest) {
        let SpawnState::Terminal { result } = &operation.state else {
            return;
        };
        let event_id = operation.operation_id.as_str();
        if !operation.terminal_trace_projected {
            let claimed = self.spawn_store().and_then(|store| {
                store
                    .lock()
                    .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                    .claim_terminal_trace_projection(event_id)
            });
            if matches!(claimed, Ok(true)) {
                if self.trace_has_event(&operation.parent_id, event_id) {
                    self.acknowledge_terminal_trace_projection(operation);
                } else {
                    let mut body = serde_json::json!({
                        "type":"tunel",
                        "subtype":"spawn_outcome",
                        "event_id":event_id,
                        "operation_id":operation.operation_id,
                    });
                    match result {
                        SpawnResult::Launched { child_id } => {
                            body["result"] = serde_json::json!("launched");
                            body["child_id"] = serde_json::json!(child_id);
                        }
                        SpawnResult::Failed { child_id, reason } => {
                            body["result"] = serde_json::json!("failed");
                            body["child_id"] = serde_json::json!(child_id);
                            body["reason"] = serde_json::json!(reason);
                        }
                        SpawnResult::Refused { reason } => {
                            body["result"] = serde_json::json!("refused");
                            body["reason"] = serde_json::json!(reason);
                        }
                        SpawnResult::Cancelled => body["result"] = serde_json::json!("cancelled"),
                    }
                    match self.record_marker(&operation.parent_id, body) {
                        Ok(()) => self.acknowledge_terminal_trace_projection(operation),
                        Err(error) => {
                            tracing::warn!(
                                parent_id = %operation.parent_id,
                                operation_id = %operation.operation_id,
                                error = %error,
                                "a spawn outcome could not be projected to the trace"
                            );
                            if let Ok(store) = self.spawn_store() {
                                if let Ok(mut store) = store.lock() {
                                    let _ = store.release_terminal_trace_projection(event_id);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.deliver_spawn_outcome_notice(operation);
    }

    fn acknowledge_terminal_trace_projection(&self, operation: &SpawnRequest) {
        let acknowledged = self.spawn_store().and_then(|store| {
            let mut store = store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?;
            match store.acknowledge_terminal_trace_projection(&operation.operation_id) {
                Ok(_) => Ok(()),
                Err(error) => {
                    if let Err(release_error) =
                        store.release_terminal_trace_projection(&operation.operation_id)
                    {
                        tracing::warn!(
                            operation_id = %operation.operation_id,
                            error = %release_error,
                            "could not release failed terminal projection claim"
                        );
                    }
                    Err(error)
                }
            }
        });
        if let Err(error) = acknowledged {
            tracing::warn!(operation_id = %operation.operation_id, error = %error, "could not persist terminal trace projection receipt");
        }
    }

    fn deliver_spawn_outcome_notice(&self, operation: &SpawnRequest) {
        let claimed = self.spawn_store().and_then(|store| {
            store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                .begin_outcome_notice_dispatch(&operation.operation_id)
        });
        match claimed {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(operation_id = %operation.operation_id, error = %error, "could not claim a spawn outcome notice");
                return;
            }
        }
        let message = CpToShim::SpawnOutcomeNotice {
            operation_id: operation.operation_id.clone(),
            result: match &operation.state {
                SpawnState::Terminal { result } => result.clone(),
                _ => return,
            },
        };
        match self.shims.send(&operation.parent_id, &message) {
            // Delivery is not complete until the shim's sink accepted it and
            // sent the typed SpawnOutcomeAck. Dispatching remains durable so
            // reconnect can replay the stable operation id safely.
            ShimWrite::Sent => {}
            ShimWrite::NotConnected => {
                if let Err(error) = self.spawn_store().and_then(|store| {
                    store
                        .lock()
                        .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                        .release_outcome_notice(&operation.operation_id)
                        .map(|_| ())
                }) {
                    tracing::warn!(operation_id = %operation.operation_id, error = %error, "could not release an offline spawn outcome notice");
                }
            }
            ShimWrite::Failed(error) => {
                // A failed write may have delivered a prefix. Keep Dispatching
                // so reconnect retries the same id, which the resident dedupes.
                tracing::warn!(operation_id = %operation.operation_id, error = %error, "spawn outcome delivery is ambiguous; it remains owed until shim ack");
            }
        }
    }

    pub(super) fn acknowledge_spawn_outcome(&self, parent_id: &str, operation_id: &str) {
        let Ok(store) = self.spawn_store() else {
            return;
        };
        let acknowledged = store.lock().ok().and_then(|mut store| {
            let operation = store.get(operation_id)?;
            (operation.parent_id == parent_id)
                .then(|| store.acknowledge_outcome_notice(operation_id).ok())
                .flatten()
        });
        if acknowledged == Some(true) {
            tracing::debug!(
                parent_id,
                operation_id,
                "shim acknowledged spawn outcome notice"
            );
        }
    }

    pub(super) fn drain_spawn_outcome_notices(&self, parent_id: &str) {
        let operations = self
            .spawn_store()
            .ok()
            .and_then(|store| {
                store
                    .lock()
                    .ok()
                    .map(|store| store.pending_outcome_notices(parent_id))
            })
            .unwrap_or_default();
        for operation in operations {
            self.deliver_spawn_outcome_notice(&operation);
        }
    }

    fn schedule_spawn(self: &Arc<Self>, operation: SpawnRequest) {
        let mut runtime = self.spawn_runtime.lock().expect("spawn runtime");
        if runtime.scheduled.insert(operation.operation_id.clone()) {
            runtime
                .queue
                .push_back((operation.operation_id, operation.parent_id));
        }
        drop(runtime);
        self.pump_spawn_workers();
    }

    fn pump_spawn_workers(self: &Arc<Self>) {
        loop {
            let next = {
                let mut runtime = self.spawn_runtime.lock().expect("spawn runtime");
                if runtime.paused || spawn_worker_limit_reached(runtime.active_workers) {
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
            };
            let Some((operation_id, parent_id)) = next else {
                return;
            };
            let cp = Arc::clone(self);
            let worker_operation_id = operation_id.clone();
            let worker_parent_id = parent_id.clone();
            let spawn = std::thread::Builder::new()
                .name("tunel-spawn-operation".into())
                .spawn(move || {
                    cp.execute_spawn_operation(&worker_operation_id);
                    let mut runtime = cp.spawn_runtime.lock().expect("spawn runtime");
                    runtime.active_workers = runtime.active_workers.saturating_sub(1);
                    runtime.active_parents.remove(&worker_parent_id);
                    runtime.scheduled.remove(&worker_operation_id);
                    drop(runtime);
                    cp.pump_spawn_workers();
                });
            if let Err(error) = spawn {
                tracing::error!(operation_id, error = %error, "could not start a bounded spawn worker");
                let mut runtime = self.spawn_runtime.lock().expect("spawn runtime");
                runtime.active_workers = runtime.active_workers.saturating_sub(1);
                runtime.active_parents.remove(&parent_id);
                runtime.queue.push_front((operation_id, parent_id));
                return;
            }
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_spawn_workers_paused(&self, paused: bool) {
        self.spawn_runtime.lock().expect("spawn runtime").paused = paused;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn spawn_workers_idle_for_test(&self) -> bool {
        let runtime = self.spawn_runtime.lock().expect("spawn runtime");
        runtime.active_workers == 0 && runtime.queue.is_empty()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn gate_next_spawn_after_reservation(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (entered, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        self.spawn_runtime
            .lock()
            .expect("spawn runtime")
            .after_reservation_gate = Some(Arc::new(ReservationGate {
            entered,
            release: std::sync::Mutex::new(release_rx),
        }));
        (entered_rx, release_tx)
    }

    #[cfg(feature = "testing")]
    fn wait_after_reservation_for_test(&self) {
        let gate = self
            .spawn_runtime
            .lock()
            .expect("spawn runtime")
            .after_reservation_gate
            .take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.lock().expect("reservation gate").recv();
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn seed_terminal_cleanup_crash_state(
        &self,
        parent_id: &str,
        child_name: &str,
    ) -> anyhow::Result<(String, String)> {
        use crate::spawn::{
            LaunchPhase, LifecycleGeneration, SpawnRequest, SpawnResult, SpawnState,
        };

        let parent = self
            .record(parent_id)
            .ok_or_else(|| anyhow::anyhow!("test parent is absent"))?;
        let authority_revision = "crash-fixture-authority";
        let mut request = SpawnRequest::new(
            parent_id,
            LifecycleGeneration {
                state: parent.state,
                state_since: parent.state_since,
            },
            authority_revision,
            child_name,
            parent.harness,
            parent.dir.clone(),
            "crash fixture",
        )?;
        let child_id = "resident-cleanup-crash-fixture".to_owned();
        {
            let store = self.spawn_store()?;
            let mut store = store.lock().expect("spawn store");
            request = store.insert_or_get(request)?;
            anyhow::ensure!(
                store.compare_and_set_state(
                    &request.operation_id,
                    &SpawnState::Queued,
                    SpawnState::Executing {
                        child_id: child_id.clone(),
                        launch_phase: LaunchPhase::Reserved,
                    },
                )?,
                "test operation could not be reserved"
            );
            anyhow::ensure!(
                store.finish_with_cleanup(
                    &request.operation_id,
                    &SpawnState::Executing {
                        child_id: child_id.clone(),
                        launch_phase: LaunchPhase::Reserved,
                    },
                    SpawnState::Terminal {
                        result: SpawnResult::Cancelled,
                    },
                    &child_id,
                )?,
                "test terminal edge could not be persisted"
            );
        }
        self.registry.with(|registry| {
            let mut child = parent;
            child.model_id = child_id.clone();
            child.unit = crate::launcher::unit_for(&child_id);
            child.name = request.name.clone();
            child.parent_id = Some(parent_id.to_owned());
            child.origin = proto::payload::ResidentOrigin::TunelSpawned;
            child.capabilities.coordinator = false;
            child.capabilities.can_spawn = false;
            registry.insert(child)
        })?;
        Ok((request.operation_id, child_id))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn seed_spawn_crash_state(
        &self,
        parent_id: &str,
        child_name: &str,
        launch_phase: LaunchPhase,
    ) -> anyhow::Result<(String, String)> {
        let parent = self
            .record(parent_id)
            .ok_or_else(|| anyhow::anyhow!("test parent is absent"))?;
        let effective = parent
            .execution
            .authority
            .effective
            .clone()
            .ok_or_else(|| anyhow::anyhow!("test parent has no effective authority"))?;
        let generation = lifecycle_generation(&parent);
        let mut operation = SpawnRequest::new(
            parent_id,
            generation,
            &effective.revision,
            child_name,
            parent.harness,
            parent.dir.clone(),
            "crash recovery fixture",
        )?;
        let child_id = child_id_for(&operation);
        operation = self
            .spawn_store()?
            .lock()
            .expect("spawn store")
            .insert_or_get(operation)?;
        anyhow::ensure!(
            self.compare_spawn_state(
                &operation,
                SpawnState::Queued,
                SpawnState::Executing {
                    child_id: child_id.clone(),
                    launch_phase: LaunchPhase::Reserved,
                },
            ),
            "test operation could not reach Reserved"
        );
        if launch_phase == LaunchPhase::MayHaveStarted {
            anyhow::ensure!(
                self.compare_spawn_state(
                    &operation,
                    SpawnState::Executing {
                        child_id: child_id.clone(),
                        launch_phase: LaunchPhase::Reserved,
                    },
                    SpawnState::Executing {
                        child_id: child_id.clone(),
                        launch_phase: LaunchPhase::MayHaveStarted,
                    },
                ),
                "test operation could not reach MayHaveStarted"
            );
        }
        let memory_bytes = self
            .memory_limit_bytes()
            .ok_or_else(|| anyhow::anyhow!("test MemoryMax is unbounded"))?;
        let directory = canonical_child_directory(
            &parent.dir,
            &operation.canonical_directory.display().to_string(),
        )?;
        let candidate = self.child_launch_spec(
            &child_id,
            &directory,
            operation.harness,
            Some(operation.prompt.clone()),
            &operation,
            &effective,
        )?;
        self.registry.with(|registry| {
            registry.reserve_named_with_id(
                crate::registry::ReservedNamedChild {
                    model_id: &child_id,
                    dir: &directory,
                    name: &operation.name,
                    parent_id,
                    origin: ResidentOrigin::TunelSpawned,
                    capabilities: ResidentCapabilities {
                        coordinator: false,
                        can_spawn: false,
                    },
                },
                |model_id| spawn_record(model_id, &operation, &candidate),
            )?;
            registry.set_launch_authority(
                &child_id,
                candidate
                    .authority_generation
                    .as_deref()
                    .expect("test spawn generation is present"),
                candidate
                    .authority_policy
                    .clone()
                    .expect("test spawn policy is present"),
            )?;
            registry.set_memory_max_bytes(&child_id, Some(memory_bytes))
        })?;
        Ok((operation.operation_id, child_id))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn seed_bound_refusal_append_before_ack(
        &self,
        parent_id: &str,
    ) -> anyhow::Result<String> {
        use crate::spawn::{BoundKind, BoundRefusalEvent, BoundRefusalKey};

        let parent = self
            .record(parent_id)
            .ok_or_else(|| anyhow::anyhow!("test parent is absent"))?;
        let key = BoundRefusalKey {
            authority_owner: parent_id.to_owned(),
            lifecycle_generation: LifecycleGeneration {
                state: parent.state,
                state_since: parent.state_since,
            },
            bound_kind: BoundKind::QueuedSpawns,
        };
        let events = self
            .spawn_store()?
            .lock()
            .expect("spawn store")
            .record_bound_refusal(key, proto::frame::now_ms())?;
        let event = events
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("test bound refusal did not open"))?;
        let event_id = event.event_id().to_owned();
        anyhow::ensure!(
            self.spawn_store()?
                .lock()
                .expect("spawn store")
                .claim_bound_refusal_event(&event_id)?,
            "test bound refusal could not be claimed"
        );
        let body = match event {
            BoundRefusalEvent::Opened {
                event_id,
                key,
                opened_at_ms,
                count,
            } => serde_json::json!({
                "type":"tunel",
                "subtype":"spawn_bound_refusal_opened",
                "event_id":event_id,
                "bound":format!("{:?}", key.bound_kind).to_ascii_lowercase(),
                "opened_at_ms":opened_at_ms,
                "count":count,
            }),
            BoundRefusalEvent::Closed { .. } => {
                anyhow::bail!("test fixture unexpectedly closed its bound refusal")
            }
        };
        self.record_marker(parent_id, body)?;
        Ok(event_id)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn fail_next_terminal_projection_ack(&self, operation_id: &str) {
        let store = self.spawn_store().expect("spawn store");
        let mut store = store.lock().expect("spawn store");
        assert!(
            store.get(operation_id).is_some(),
            "test operation is absent"
        );
        store.fail_next_terminal_projection_ack_for_test();
    }

    #[cfg(feature = "testing")]
    pub(crate) fn release_bound_refusal_claim(&self, event_id: &str) {
        self.spawn_store()
            .expect("spawn store")
            .lock()
            .expect("spawn store")
            .release_bound_refusal_event(event_id)
            .expect("release bound-refusal claim");
    }

    #[cfg(feature = "testing")]
    pub(crate) fn fail_next_bound_refusal_ack(&self, event_id: &str) -> anyhow::Result<()> {
        let store = self.spawn_store().expect("spawn store");
        let mut store = store.lock().expect("spawn store");
        anyhow::ensure!(
            store
                .pending_bound_refusal_events()
                .iter()
                .any(|event| event.event_id() == event_id),
            "test bound-refusal event is absent"
        );
        store.fail_next_bound_refusal_ack_for_test();
        Ok(())
    }

    pub(crate) fn recover_spawn_operations(self: &Arc<Self>) {
        let operations = self
            .spawn_store()
            .ok()
            .and_then(|store| store.lock().ok().map(|store| store.all()))
            .unwrap_or_default();
        for operation in operations {
            match operation.state {
                SpawnState::Queued | SpawnState::Executing { .. } => self.schedule_spawn(operation),
                SpawnState::Terminal { .. } => {
                    self.cleanup_terminal_child(&operation);
                    self.project_terminal_operation(&operation);
                }
            }
        }
        if let Ok(store) = self.spawn_store() {
            let events = store
                .lock()
                .map(|store| store.pending_bound_refusal_events())
                .unwrap_or_default();
            for event in events {
                self.project_bound_refusal(&event);
            }
        }
    }

    fn execute_spawn_operation(self: &Arc<Self>, operation_id: &str) {
        let operation = match self
            .spawn_store()
            .map(|store| store.lock().expect("spawn store").get(operation_id))
        {
            Ok(Some(operation)) => operation,
            _ => return,
        };
        match operation.state.clone() {
            SpawnState::Queued => self.reserve_and_launch_spawn(operation),
            SpawnState::Executing {
                child_id,
                launch_phase: LaunchPhase::Reserved,
            } => self.recover_reserved_spawn(operation, &child_id),
            SpawnState::Executing {
                child_id,
                launch_phase: LaunchPhase::MayHaveStarted,
            } => self.reconcile_may_have_started(operation, &child_id),
            SpawnState::Terminal { .. } => self.project_terminal_operation(&operation),
        }
    }

    fn reserve_and_launch_spawn(self: &Arc<Self>, operation: SpawnRequest) {
        let _admission = self.spawn_admission.lock().expect("spawn admission");
        let child_id = child_id_for(&operation);
        let parent = match self.current_parent(&operation.parent_id) {
            Ok(parent)
                if lifecycle_generation(&parent.record) == operation.lifecycle_generation
                    && parent.effective.revision == operation.authority_revision =>
            {
                parent
            }
            _ => {
                self.finish_queued(
                    &operation,
                    SpawnState::Terminal {
                        result: SpawnResult::Cancelled,
                    },
                );
                return;
            }
        };
        if self.require_live_parent(&parent).is_err() {
            self.finish_queued(
                &operation,
                SpawnState::Terminal {
                    result: SpawnResult::Cancelled,
                },
            );
            return;
        }
        let directory = match canonical_child_directory(
            &parent.record.dir,
            &operation.canonical_directory.display().to_string(),
        ) {
            Ok(directory) => directory,
            Err(error) => {
                self.finish_queued(
                    &operation,
                    SpawnState::Terminal {
                        result: SpawnResult::Refused {
                            reason: error.to_string(),
                        },
                    },
                );
                return;
            }
        };
        let memory_bytes = match self.memory_limit_bytes() {
            Some(bytes) => bytes,
            None => {
                self.note_bound_refusal(&parent, BoundKind::IndependentMemoryBudget);
                self.finish_queued(
                    &operation,
                    SpawnState::Terminal {
                        result: SpawnResult::Refused {
                            reason: "the configured MemoryMax cannot be bounded".into(),
                        },
                    },
                );
                return;
            }
        };
        let candidate = match self.child_launch_spec(
            &child_id,
            &directory,
            operation.harness,
            Some(operation.prompt.clone()),
            &operation,
            &parent.effective,
        ) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.finish_queued(
                    &operation,
                    SpawnState::Terminal {
                        result: SpawnResult::Refused {
                            reason: error.to_string(),
                        },
                    },
                );
                return;
            }
        };
        let reserved = SpawnState::Executing {
            child_id: child_id.clone(),
            launch_phase: LaunchPhase::Reserved,
        };
        if !self.compare_spawn_state(&operation, SpawnState::Queued, reserved.clone()) {
            return;
        }
        let mut reserved_operation = operation.clone();
        reserved_operation.state = reserved;
        let reservation = self.registry.with(|registry| {
            let current = registry
                .get(&operation.parent_id)
                .ok_or_else(|| anyhow::anyhow!("the parent resident is no longer registered"))?;
            if lifecycle_generation(current) != operation.lifecycle_generation
                || current.execution.authority.effective_generation
                    != parent.record.execution.authority.effective_generation
                || current
                    .execution
                    .authority
                    .effective
                    .as_ref()
                    .map(|policy| policy.revision.as_str())
                    != Some(operation.authority_revision.as_str())
                || current.state != ResidentState::Running
            {
                anyhow::bail!("the parent generation changed before child reservation");
            }
            if let Some(kind) = quota_violation(
                registry.list(),
                &operation.parent_id,
                None,
                Some(memory_bytes),
                true,
            ) {
                return Ok(Some(kind));
            }
            if registry
                .list()
                .iter()
                .any(|record| record.name == operation.name)
            {
                anyhow::bail!("resident name '{}' is already in use", operation.name);
            }
            registry.reserve_named_with_id(
                crate::registry::ReservedNamedChild {
                    model_id: &child_id,
                    dir: &directory,
                    name: &operation.name,
                    parent_id: &operation.parent_id,
                    origin: ResidentOrigin::TunelSpawned,
                    capabilities: ResidentCapabilities {
                        coordinator: false,
                        can_spawn: false,
                    },
                },
                |model_id| spawn_record(model_id, &operation, &candidate),
            )?;
            registry.set_launch_authority(
                &child_id,
                candidate
                    .authority_generation
                    .as_deref()
                    .expect("spawn generation is present"),
                candidate
                    .authority_policy
                    .clone()
                    .expect("spawn policy is present"),
            )?;
            registry.set_memory_max_bytes(&child_id, Some(memory_bytes))?;
            Ok(None)
        });
        match reservation {
            Err(error) => {
                self.finish_reserved(
                    &operation,
                    &child_id,
                    SpawnResult::Refused {
                        reason: error.to_string(),
                    },
                    true,
                );
                return;
            }
            Ok(Some(kind)) => {
                self.note_bound_refusal(&parent, kind);
                self.finish_reserved(
                    &operation,
                    &child_id,
                    SpawnResult::Refused {
                        reason: bound_detail(kind).into(),
                    },
                    true,
                );
                return;
            }
            Ok(None) => {}
        }
        // The cross-file admission gate protects the durable operation and
        // registry reservation, not an external launcher call. Keeping it
        // held there would silently reduce the configured four workers to
        // one global launch at a time.
        drop(_admission);
        self.launch_spawn_after_reservation(
            reserved_operation,
            child_id,
            directory,
            parent,
            candidate,
            memory_bytes,
        );
    }

    fn recover_reserved_spawn(self: &Arc<Self>, operation: SpawnRequest, child_id: &str) {
        let _admission = self.spawn_admission.lock().expect("spawn admission");
        let parent = match self.current_parent(&operation.parent_id) {
            Ok(parent)
                if lifecycle_generation(&parent.record) == operation.lifecycle_generation
                    && parent.effective.revision == operation.authority_revision =>
            {
                parent
            }
            _ => {
                self.finish_reserved(&operation, child_id, SpawnResult::Cancelled, true);
                return;
            }
        };
        if self.require_live_parent(&parent).is_err() {
            self.finish_reserved(&operation, child_id, SpawnResult::Cancelled, true);
            return;
        }
        let directory = match canonical_child_directory(
            &parent.record.dir,
            &operation.canonical_directory.display().to_string(),
        ) {
            Ok(directory) => directory,
            Err(error) => {
                self.finish_reserved(
                    &operation,
                    child_id,
                    SpawnResult::Refused {
                        reason: error.to_string(),
                    },
                    true,
                );
                return;
            }
        };
        let memory_bytes = self.memory_limit_bytes();
        let Some(memory_bytes) = memory_bytes else {
            self.finish_reserved(
                &operation,
                child_id,
                SpawnResult::Refused {
                    reason: "the configured MemoryMax cannot be bounded".into(),
                },
                true,
            );
            return;
        };
        let candidate = match self.child_launch_spec(
            child_id,
            &directory,
            operation.harness,
            Some(operation.prompt.clone()),
            &operation,
            &parent.effective,
        ) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.finish_reserved(
                    &operation,
                    child_id,
                    SpawnResult::Refused {
                        reason: error.to_string(),
                    },
                    true,
                );
                return;
            }
        };
        // A crash may have persisted `Reserved` immediately before the child
        // registry insert. Recreate that exact id idempotently before the
        // second pre-launch validation; never infer that the row exists from
        // the operation record alone.
        let reservation = self.registry.with(|registry| {
            let current = registry
                .get(&operation.parent_id)
                .ok_or_else(|| anyhow::anyhow!("the parent resident is no longer registered"))?;
            if lifecycle_generation(current) != operation.lifecycle_generation
                || current.state != ResidentState::Running
                || current.execution.authority.effective_generation
                    != parent.record.execution.authority.effective_generation
                || current
                    .execution
                    .authority
                    .effective
                    .as_ref()
                    .map(|policy| policy.revision.as_str())
                    != Some(operation.authority_revision.as_str())
            {
                anyhow::bail!("the parent generation changed before reservation recovery");
            }
            if registry
                .list()
                .iter()
                .any(|record| record.name == operation.name && record.model_id != child_id)
            {
                anyhow::bail!("resident name '{}' is already in use", operation.name);
            }
            if let Some(kind) = quota_violation(
                registry.list(),
                &operation.parent_id,
                Some(child_id),
                Some(memory_bytes),
                false,
            ) {
                anyhow::bail!("{}", bound_detail(kind));
            }
            registry.reserve_named_with_id(
                crate::registry::ReservedNamedChild {
                    model_id: child_id,
                    dir: &directory,
                    name: &operation.name,
                    parent_id: &operation.parent_id,
                    origin: ResidentOrigin::TunelSpawned,
                    capabilities: ResidentCapabilities {
                        coordinator: false,
                        can_spawn: false,
                    },
                },
                |model_id| spawn_record(model_id, &operation, &candidate),
            )?;
            registry.set_launch_authority(
                child_id,
                candidate
                    .authority_generation
                    .as_deref()
                    .expect("spawn generation is present"),
                candidate
                    .authority_policy
                    .clone()
                    .expect("spawn policy is present"),
            )?;
            registry.set_memory_max_bytes(child_id, Some(memory_bytes))?;
            Ok(())
        });
        if let Err(error) = reservation {
            self.finish_reserved(
                &operation,
                child_id,
                SpawnResult::Refused {
                    reason: error.to_string(),
                },
                true,
            );
            return;
        }
        drop(_admission);
        self.launch_spawn_after_reservation(
            operation,
            child_id.to_owned(),
            directory,
            parent,
            candidate,
            memory_bytes,
        );
    }

    fn launch_spawn_after_reservation(
        self: &Arc<Self>,
        operation: SpawnRequest,
        child_id: String,
        directory: PathBuf,
        parent: ParentSnapshot,
        candidate: LaunchSpec,
        memory_bytes: u64,
    ) {
        let resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => {
                self.finish_reserved(
                    &operation,
                    &child_id,
                    SpawnResult::Refused {
                        reason: error.to_string(),
                    },
                    true,
                );
                return;
            }
        };
        #[cfg(feature = "testing")]
        self.wait_after_reservation_for_test();

        // Re-resolve the path and re-read the parent immediately before the
        // may-have-started write. No registry lock is held across filesystem
        // work or the external launcher call.
        let latest_dir = canonical_child_directory(
            &parent.record.dir,
            &operation.canonical_directory.display().to_string(),
        );
        let latest_parent = self.current_parent(&operation.parent_id);
        let parent_current = latest_parent.as_ref().is_ok_and(|latest| {
            lifecycle_generation(&latest.record) == operation.lifecycle_generation
                && latest.effective.revision == operation.authority_revision
                && self.require_live_parent(latest).is_ok()
        });
        let valid = latest_dir.ok().as_ref() == Some(&directory)
            && parent_current
            && self
                .require_child_policy(&candidate, &parent.effective)
                .is_ok();
        let quota = self.registry.with(|registry| {
            let Some(current_parent) = registry.get(&operation.parent_id) else {
                anyhow::bail!("the parent resident was removed before launch");
            };
            if lifecycle_generation(current_parent) != operation.lifecycle_generation
                || current_parent.state != ResidentState::Running
                || current_parent.execution.authority.effective_generation
                    != parent.record.execution.authority.effective_generation
                || current_parent
                    .execution
                    .authority
                    .effective
                    .as_ref()
                    .map(|policy| policy.revision.as_str())
                    != Some(operation.authority_revision.as_str())
            {
                anyhow::bail!("the parent generation changed before launch");
            }
            let Some(child) = registry.get(&child_id) else {
                anyhow::bail!("the reserved child record disappeared before launch");
            };
            if child.parent_id.as_deref() != Some(&operation.parent_id)
                || child.name != operation.name
                || child.dir != directory
            {
                anyhow::bail!("the reserved child identity changed before launch");
            }
            Ok(quota_violation(
                registry.list(),
                &operation.parent_id,
                Some(&child_id),
                Some(memory_bytes),
                false,
            ))
        });
        let quota = match quota {
            Ok(quota) => quota,
            Err(error) => {
                tracing::warn!(operation_id = %operation.operation_id, error = %error, "spawn pre-launch reservation check failed");
                self.finish_reserved(&operation, &child_id, SpawnResult::Cancelled, true);
                return;
            }
        };
        if let Some(kind) = quota {
            self.note_bound_refusal(&parent, kind);
            self.finish_reserved(
                &operation,
                &child_id,
                SpawnResult::Refused {
                    reason: bound_detail(kind).into(),
                },
                true,
            );
            return;
        }
        if !valid {
            let result = if !parent_current {
                SpawnResult::Cancelled
            } else {
                SpawnResult::Refused {
                    reason: "a delegation bound or authority check changed before launch".into(),
                }
            };
            self.finish_reserved(&operation, &child_id, result, true);
            return;
        }
        let may_have_started = SpawnState::Executing {
            child_id: child_id.clone(),
            launch_phase: LaunchPhase::MayHaveStarted,
        };
        if !self.compare_spawn_state(
            &operation,
            operation.state.clone(),
            may_have_started.clone(),
        ) {
            return;
        }
        let mut started_operation = operation.clone();
        started_operation.state = may_have_started;
        let launched = self.launch_reserved_resident(
            &resource_admission,
            &child_id,
            &directory,
            operation.harness,
            super::LaunchOptions {
                prompt: Some(operation.prompt.clone()),
                resume: None,
                harness_model: None,
                // A child starts on the harness's own backend, whoever
                // serves its parent: nothing on a spawn names a provider.
                provider: None,
                authority_generation: candidate.authority_generation.clone(),
                authority_policy: candidate.authority_policy.clone(),
            },
        );
        let result = match launched {
            Ok(()) => SpawnResult::Launched {
                child_id: child_id.clone(),
            },
            Err(error) => SpawnResult::Failed {
                child_id: child_id.clone(),
                reason: error.to_string(),
            },
        };
        self.finish_reserved(&started_operation, &child_id, result, false);
    }

    fn reconcile_may_have_started(&self, operation: SpawnRequest, child_id: &str) {
        let Some(child) = self.record(child_id) else {
            return;
        };
        match self.launcher.liveness(&child.unit) {
            Liveness::Alive => {
                self.finish_reserved(
                    &operation,
                    child_id,
                    SpawnResult::Launched {
                        child_id: child_id.to_owned(),
                    },
                    false,
                );
            }
            Liveness::Gone => {
                let _ = self.registry.with(|registry| {
                    registry.apply(
                        child_id,
                        &lifecycle::Event::StartupDeadlinePassed {
                            liveness: Liveness::Gone,
                        },
                    )?;
                    Ok(())
                });
                self.finish_reserved(
                    &operation,
                    child_id,
                    SpawnResult::Failed {
                        child_id: child_id.to_owned(),
                        reason: "the launcher outcome was interrupted; the unit is confirmed gone"
                            .into(),
                    },
                    false,
                );
            }
            Liveness::Unknown(_) => {
                // Preserve the registry stop target and executing operation;
                // absence of a positive death result is not terminal.
            }
        }
    }

    fn compare_spawn_state(
        &self,
        operation: &SpawnRequest,
        expected: SpawnState,
        next: SpawnState,
    ) -> bool {
        self.spawn_store()
            .and_then(|store| {
                store.lock().expect("spawn store").compare_and_set_state(
                    &operation.operation_id,
                    &expected,
                    next,
                )
            })
            .unwrap_or(false)
    }

    fn finish_queued(&self, operation: &SpawnRequest, next: SpawnState) {
        let _ = self.compare_spawn_state(operation, SpawnState::Queued, next);
        let terminal = self
            .spawn_store()
            .ok()
            .and_then(|store| store.lock().ok()?.get(&operation.operation_id));
        if let Some(terminal) = terminal {
            self.project_terminal_operation(&terminal);
        }
    }

    fn finish_reserved(
        &self,
        operation: &SpawnRequest,
        child_id: &str,
        result: SpawnResult,
        remove_child: bool,
    ) {
        let next = SpawnState::Terminal { result };
        let committed = self.spawn_store().and_then(|store| {
            let mut store = store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?;
            if remove_child {
                store.finish_with_cleanup(&operation.operation_id, &operation.state, next, child_id)
            } else {
                store.compare_and_set_state(&operation.operation_id, &operation.state, next)
            }
        });
        if !matches!(committed, Ok(true)) {
            tracing::warn!(operation_id = %operation.operation_id, ?committed, "spawn terminal state was not committed");
            return;
        }
        let terminal = self
            .spawn_store()
            .ok()
            .and_then(|store| store.lock().ok()?.get(&operation.operation_id));
        if let Some(terminal) = terminal {
            self.cleanup_terminal_child(&terminal);
            self.project_terminal_operation(&terminal);
        }
    }

    fn cleanup_terminal_child(&self, operation: &SpawnRequest) {
        let Some(child_id) = operation.cleanup_child_id.as_deref() else {
            return;
        };
        let removed = self.registry.with(|registry| {
            let owned_by_operation = registry.get(child_id).is_some_and(|record| {
                record.parent_id.as_deref() == Some(operation.parent_id.as_str())
                    && record.name == operation.name
                    && record.origin == ResidentOrigin::TunelSpawned
            });
            if owned_by_operation {
                registry.remove(child_id).map(|_| ())
            } else {
                Ok(())
            }
        });
        if let Err(error) = removed {
            tracing::warn!(operation_id = %operation.operation_id, child_id, error = %error, "could not clean terminal child reservation");
            return;
        }
        if let Err(error) = self.spawn_store().and_then(|store| {
            store
                .lock()
                .map_err(|_| anyhow::anyhow!("spawn store lock poisoned"))?
                .acknowledge_child_cleanup(&operation.operation_id, child_id)
                .map(|_| ())
        }) {
            tracing::warn!(operation_id = %operation.operation_id, child_id, error = %error, "could not acknowledge terminal child cleanup");
        }
    }
}

fn lifecycle_generation(record: &ResidentRecord) -> LifecycleGeneration {
    LifecycleGeneration {
        state: record.state,
        state_since: record.state_since,
    }
}

fn queued_spawn_limit_reached(queued: usize) -> bool {
    queued >= MAX_QUEUED_SPAWNS
}

fn spawn_worker_limit_reached(active_workers: usize) -> bool {
    active_workers >= MAX_SPAWN_WORKERS
}

fn canonical_child_directory(parent: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    let asked = Path::new(requested);
    if asked
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        anyhow::bail!("the child directory may not lexically escape its parent workspace");
    }
    let candidate = if asked.is_absolute() {
        asked.to_path_buf()
    } else {
        parent.join(asked)
    };
    let canonical = candidate.canonicalize().with_context(|| {
        format!(
            "the child directory {} could not be resolved",
            candidate.display()
        )
    })?;
    if !canonical.is_dir() {
        anyhow::bail!("the child directory is not a directory");
    }
    if !canonical.starts_with(parent) {
        anyhow::bail!("the child directory resolves outside the parent's canonical workspace");
    }
    Ok(canonical)
}

fn child_id_for(operation: &SpawnRequest) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(operation.key.as_str().as_bytes());
    format!("spawn-{}", hex::encode(&digest[..20]))
}

fn authority_generation_for(operation: &SpawnRequest) -> String {
    format!(
        "spawn-{}",
        operation
            .key
            .as_str()
            .rsplit(':')
            .next()
            .unwrap_or_default()
    )
}

fn spawn_record(model_id: &str, operation: &SpawnRequest, spec: &LaunchSpec) -> ResidentRecord {
    let now = proto::frame::now_ms();
    ResidentRecord {
        model_id: model_id.to_owned(),
        unit: crate::launcher::unit_for(model_id),
        dir: operation.canonical_directory.clone(),
        mandate_path: operation.canonical_directory.join("agents/mandate.md"),
        session_id: None,
        state: ResidentState::Starting,
        last_trace_ts: now,
        disk_bytes: 0,
        reason: None,
        created_at: now,
        state_since: now,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: operation.harness,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: operation.name.clone(),
        parent_id: Some(operation.parent_id.clone()),
        origin: ResidentOrigin::TunelSpawned,
        capabilities: ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: ResidentExecution {
            kind: ExecutionKind::Independent,
            execution_owner_id: model_id.to_owned(),
            authority_owner_id: model_id.to_owned(),
            authority: AuthorityEvidence {
                launch_generation: spec.authority_generation.clone(),
                launch_policy: spec.authority_policy.clone(),
                effective_generation: None,
                effective: None,
            },
            ..ResidentExecution::default()
        },
    }
}

fn quota_violation(
    records: Vec<&ResidentRecord>,
    parent_id: &str,
    current_child_id: Option<&str>,
    requested_memory: Option<u64>,
    adding: bool,
) -> Option<BoundKind> {
    let parent = records.iter().find(|record| record.model_id == parent_id)?;
    let root_id = delegation_root(&records, parent);
    let parent_depth = delegation_depth(&records, parent)?;
    if parent_depth + usize::from(adding) > MAX_INDEPENDENT_DELEGATION_DEPTH {
        return Some(BoundKind::IndependentTreeResidents);
    }
    let active = |record: &ResidentRecord| {
        record.execution.kind == ExecutionKind::Independent
            && !matches!(
                record.state,
                ResidentState::Stopped | ResidentState::HandedOff
            )
    };
    // A native row keeps the outer `Running` for its whole life and runs
    // inside its owner's unit; it is bounded by the harness, never here.
    let global = records.iter().filter(|record| active(record)).count();
    if global + usize::from(adding) > MAX_GLOBAL_RUNNING_RESIDENTS {
        return Some(BoundKind::GlobalRunningResidents);
    }
    let tree = records
        .iter()
        .filter(|record| active(record) && delegation_root(&records, record) == root_id)
        .collect::<Vec<_>>();
    if tree.len() + usize::from(adding) > MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS {
        return Some(BoundKind::IndependentTreeResidents);
    }
    let mut total = 0_u64;
    for record in tree {
        if Some(record.model_id.as_str()) == current_child_id {
            continue;
        }
        let Some(bytes) = record.execution.memory_max_bytes else {
            return Some(BoundKind::IndependentMemoryBudget);
        };
        let Some(next) = total.checked_add(bytes) else {
            return Some(BoundKind::IndependentMemoryBudget);
        };
        total = next;
    }
    if let Some(bytes) = requested_memory {
        if let Some(next) = total.checked_add(bytes) {
            total = next;
        } else {
            return Some(BoundKind::IndependentMemoryBudget);
        }
    }
    if total > INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET {
        return Some(BoundKind::IndependentMemoryBudget);
    }
    None
}

fn delegation_root(records: &[&ResidentRecord], record: &ResidentRecord) -> String {
    let mut current = record;
    let mut visited = HashSet::new();
    while let Some(parent_id) = current.parent_id.as_deref() {
        if !visited.insert(current.model_id.as_str()) {
            break;
        }
        let Some(parent) = records
            .iter()
            .find(|candidate| candidate.model_id == parent_id)
        else {
            break;
        };
        if parent.execution.kind != ExecutionKind::Independent {
            break;
        }
        current = parent;
    }
    current.model_id.clone()
}

fn delegation_depth(records: &[&ResidentRecord], record: &ResidentRecord) -> Option<usize> {
    let mut current = record;
    let mut depth = 0;
    let mut visited = HashSet::new();
    while let Some(parent_id) = current.parent_id.as_deref() {
        if !visited.insert(current.model_id.as_str()) {
            return None;
        }
        let parent = records
            .iter()
            .find(|candidate| candidate.model_id == parent_id)?;
        if parent.execution.kind != ExecutionKind::Independent {
            break;
        }
        depth += 1;
        current = parent;
    }
    Some(depth)
}

pub(super) fn bound_detail(kind: BoundKind) -> &'static str {
    match kind {
        BoundKind::GlobalRunningResidents => "the global live-resident limit has been reached",
        BoundKind::IndependentTreeResidents => {
            "the independent delegation-tree size or depth limit has been reached"
        }
        BoundKind::IndependentMemoryBudget => {
            "the independent delegation-tree memory budget has been reached or cannot be measured"
        }
        BoundKind::QueuedSpawns => "the queued spawn-operation limit has been reached",
        BoundKind::NativeDepth => "the native delegation depth limit has been reached",
        BoundKind::NativeConcurrency => "the native concurrency limit has been reached",
    }
}

/// Parses the bounded systemd MemoryMax forms used by `ResidentLimits`.
/// Unknown spellings, `infinity`, and values that overflow are refused.
pub fn parse_memory_max(value: &str) -> anyhow::Result<u64> {
    let value = value.trim();
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        anyhow::bail!("MemoryMax is not a finite byte quantity");
    }
    let number: u64 = value[..digits].parse()?;
    let suffix = value[digits..].trim().to_ascii_lowercase();
    let power = match suffix.as_str() {
        "" | "b" | "byte" | "bytes" => 0_u32,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        "p" | "pb" | "pib" => 5,
        "e" | "eb" | "eib" => 6,
        _ => anyhow::bail!("MemoryMax has an unsupported suffix"),
    };
    number
        .checked_mul(
            1024_u64
                .checked_pow(power)
                .context("MemoryMax multiplier overflow")?,
        )
        .context("MemoryMax overflows the byte counter")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: usize, parent: Option<usize>, memory: u64) -> ResidentRecord {
        serde_json::from_value(serde_json::json!({
            "model_id": format!("resident-{id}"),
            "unit": format!("resident-resident-{id}.service"),
            "dir": "/srv/work/project",
            "mandate_path": "/srv/work/project/agents/mandate.md",
            "session_id": null,
            "state": "running",
            "last_trace_ts": 1,
            "disk_bytes": 0,
            "harness": "codex",
            "name": format!("Resident {id}"),
            "parent_id": parent.map(|parent| format!("resident-{parent}")),
            "origin": if parent.is_some() { "tunel-spawned" } else { "operator" },
            "execution": {
                "kind": "independent",
                "execution_owner_id": format!("resident-{id}"),
                "authority_owner_id": format!("resident-{id}"),
                "memory_max_bytes": memory
            }
        }))
        .unwrap()
    }

    #[test]
    fn configured_memory_ceilings_parse_to_bytes_and_reject_unbounded_forms() {
        assert_eq!(parse_memory_max("8G").unwrap(), 8_589_934_592);
        assert_eq!(parse_memory_max("32 GiB").unwrap(), 34_359_738_368);
        assert!(parse_memory_max("infinity").is_err());
        assert!(parse_memory_max("999999999999999999999G").is_err());
    }

    fn native(id: usize, owner: usize, native_state: &str) -> ResidentRecord {
        serde_json::from_value(serde_json::json!({
            "model_id": format!("native-{id:040x}"),
            "unit": "",
            "dir": "/srv/work/project",
            "mandate_path": "/srv/work/project/agents/mandate.md",
            "session_id": null,
            "state": "running",
            "last_trace_ts": 1,
            "disk_bytes": 0,
            "harness": "claude-code",
            "name": format!("Native {id}"),
            "parent_id": format!("resident-{owner}"),
            "origin": "native",
            "execution": {
                "kind": "native",
                "execution_owner_id": format!("resident-{owner}"),
                "authority_owner_id": format!("resident-{owner}"),
                "native_state": native_state
            }
        }))
        .unwrap()
    }

    #[test]
    fn global_spawn_bound_counts_live_independent_residents_inclusively() {
        let rows = (0..MAX_GLOBAL_RUNNING_RESIDENTS)
            .map(|id| record(id, None, 1024))
            .collect::<Vec<_>>();
        let refs = rows.iter().collect::<Vec<_>>();
        assert_eq!(
            quota_violation(
                refs[..MAX_GLOBAL_RUNNING_RESIDENTS - 1].to_vec(),
                "resident-0",
                None,
                Some(1024),
                true,
            ),
            None
        );
        assert_eq!(
            quota_violation(refs, "resident-0", None, Some(1024), true),
            Some(BoundKind::GlobalRunningResidents)
        );
    }

    #[test]
    fn native_rows_never_consume_the_global_spawn_bound() {
        let mut rows = vec![record(0, None, 1024)];
        for (id, state) in ["detached", "unknown", "running"]
            .into_iter()
            .cycle()
            .take(3 * MAX_GLOBAL_RUNNING_RESIDENTS)
            .enumerate()
        {
            rows.push(native(id, 0, state));
        }
        let refs = rows.iter().collect::<Vec<_>>();
        assert_eq!(
            quota_violation(refs, "resident-0", None, Some(1024), true),
            None,
            "native logical rows are not independent residents"
        );
    }

    #[test]
    fn delegation_tree_count_depth_and_memory_boundaries_are_inclusive() {
        let tree = (0..MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS)
            .map(|id| record(id, id.checked_sub(1), 4 * 1024 * 1024 * 1024))
            .collect::<Vec<_>>();
        let tree_refs = tree.iter().collect::<Vec<_>>();
        assert_eq!(
            quota_violation(
                tree_refs.clone(),
                "resident-6",
                None,
                Some(4 * 1024 * 1024 * 1024),
                true,
            ),
            Some(BoundKind::IndependentTreeResidents)
        );
        assert_eq!(
            quota_violation(tree_refs.clone(), "resident-6", None, Some(1), true,),
            Some(BoundKind::IndependentTreeResidents)
        );

        let four = (0..MAX_INDEPENDENT_DELEGATION_DEPTH)
            .map(|id| {
                let memory = match id {
                    0 => 8 * 1024 * 1024 * 1024,
                    1 | 2 => 6 * 1024 * 1024 * 1024,
                    _ => 4 * 1024 * 1024 * 1024,
                };
                record(id, id.checked_sub(1), memory)
            })
            .collect::<Vec<_>>();
        let four_refs = four.iter().collect::<Vec<_>>();
        assert_eq!(
            quota_violation(
                four_refs.clone(),
                "resident-3",
                None,
                Some(8 * 1024 * 1024 * 1024),
                true,
            ),
            None,
            "depth four and exactly 32 GiB are allowed"
        );
        assert_eq!(
            quota_violation(
                four_refs,
                "resident-3",
                None,
                Some(8 * 1024 * 1024 * 1024 + 1),
                true,
            ),
            Some(BoundKind::IndependentMemoryBudget),
            "one byte beyond the tree memory ceiling is refused"
        );
        let five = (0..=MAX_INDEPENDENT_DELEGATION_DEPTH)
            .map(|id| record(id, id.checked_sub(1), 1))
            .collect::<Vec<_>>();
        let five_refs = five.iter().collect::<Vec<_>>();
        assert_eq!(
            quota_violation(five_refs, "resident-4", None, Some(1), true),
            Some(BoundKind::IndependentTreeResidents),
            "a child below depth four is refused"
        );
    }

    #[test]
    fn operation_queue_and_worker_admission_stop_at_controller_boundaries() {
        assert!(!queued_spawn_limit_reached(MAX_QUEUED_SPAWNS - 1));
        assert!(queued_spawn_limit_reached(MAX_QUEUED_SPAWNS));
        assert!(!spawn_worker_limit_reached(MAX_SPAWN_WORKERS - 1));
        assert!(spawn_worker_limit_reached(MAX_SPAWN_WORKERS));
    }
}

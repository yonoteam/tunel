//! Authenticated, durable message routing between independent residents.
//!
//! The coordinator boundary is enforced here rather than in the MCP parser:
//! MCP arguments never carry identity, and every decision starts from the
//! registered resident id and epoch of the shim connection.

use std::sync::Arc;
use std::time::Instant;

use crate::adapter::{CpToShim, McpRequest, McpResponse, ResidentMessageOutcome, ResidentSummary};
use crate::exchange::{CoordinatorPrincipal, ReplyPrincipal};
use crate::message_journal::{
    MessageDirection, MessageDraft, MessageOutcome, MessageProjection, MessageRecord,
    OutcomeTransitionResult, PROJECTION_RECEIPT_VERSION,
};
use crate::registry::{ResidentRecord, ResidentState};
use proto::payload::ExecutionKind;

use super::messaging::MessageProjectionGuard;
use super::DaemonParts;

const PROJECTION_ORIGIN_VERSION: u16 = 1;

#[cfg(feature = "testing")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoordinatorFault {
    AfterMessageJournalAppend,
    AfterExchangeCommit,
    BeforeMessageDispatch,
    AfterMessageSocketWrite,
    FailDeadlineUnknownTransition,
    ProjectionAfterDurableOutcome,
    AfterRetirementControlRetired,
    AfterRetirementTraceDeletion,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CoordinatorOriginProjection {
    version: u16,
    coordinator_id: String,
    coordinator_name: String,
}

pub(super) fn handle_request(
    cp: &Arc<super::Cp>,
    caller_id: &str,
    epoch: Option<u64>,
    request_id: &str,
    request: McpRequest,
) -> bool {
    match request {
        McpRequest::ListTools => {
            let coordinator = authenticated_coordinator(cp, caller_id, epoch).is_ok();
            let recipient = authenticated_reply_recipient(cp, caller_id, epoch);
            let launch_resident = super::resident_ops::launch_resident_enabled_for(cp, caller_id);
            send_response(
                cp,
                caller_id,
                epoch,
                request_id,
                McpResponse::ToolDefinitions {
                    tools: crate::mcp::tool_definitions_for(
                        coordinator,
                        recipient,
                        launch_resident,
                    ),
                },
            );
            true
        }
        McpRequest::ListResidents => {
            let response = list_residents(cp, caller_id, epoch, None);
            send_response(cp, caller_id, epoch, request_id, response);
            true
        }
        McpRequest::ListResidentsAfter { after } => {
            let response = list_residents(cp, caller_id, epoch, Some(&after));
            send_response(cp, caller_id, epoch, request_id, response);
            true
        }
        McpRequest::SendMessage { to, text } => {
            start_message_worker(
                cp,
                caller_id,
                epoch,
                request_id,
                MessageRequest::Send { to, text },
            );
            true
        }
        McpRequest::ReplyMessage { exchange_id, text } => {
            start_message_worker(
                cp,
                caller_id,
                epoch,
                request_id,
                MessageRequest::Reply { exchange_id, text },
            );
            true
        }
        _ => false,
    }
}

enum MessageRequest {
    Send { to: String, text: String },
    Reply { exchange_id: String, text: String },
}

fn start_message_worker(
    cp: &Arc<super::Cp>,
    caller_id: &str,
    epoch: Option<u64>,
    request_id: &str,
    request: MessageRequest,
) {
    let Some(slot) = cp.take_worker_slot() else {
        send_response(
            cp,
            caller_id,
            epoch,
            request_id,
            refused("bounded message worker capacity is full"),
        );
        return;
    };
    let cp = cp.clone();
    let caller_id = caller_id.to_owned();
    let request_id = request_id.to_owned();
    let deadline = Instant::now() + crate::message_journal::MESSAGE_OUTCOME_DEADLINE;
    std::thread::spawn(move || {
        let _slot = slot;
        if let Some(response) = route_and_wait(&cp, &caller_id, epoch, request, deadline) {
            send_response(&cp, &caller_id, epoch, &request_id, response);
        }
    });
}

fn route_and_wait(
    cp: &Arc<super::Cp>,
    caller_id: &str,
    caller_epoch: Option<u64>,
    request: MessageRequest,
    deadline: Instant,
) -> Option<McpResponse> {
    let mut durable_record = None;
    let mut bytes_written = false;
    #[cfg(feature = "testing")]
    let crash_after_commit = std::cell::Cell::new(false);
    let result = (|| -> anyhow::Result<MessageRecord> {
        let epoch = caller_epoch.ok_or_else(|| anyhow::anyhow!("caller shim epoch is missing"))?;
        let caller_lease = cp
            .shims
            .lease_if_epoch(caller_id, epoch)
            .ok_or_else(|| anyhow::anyhow!("caller shim epoch is stale"))?;

        let record = match request {
            MessageRequest::Send { to, text } => {
                let snapshot = cp.registry.with(|registry| {
                    let sender = registry
                        .get(caller_id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("coordinator is not registered"))?;
                    if sender.execution.kind != ExecutionKind::Independent
                        || !sender.capabilities.coordinator
                    {
                        anyhow::bail!("message initiation requires an independent coordinator");
                    }
                    let matches: Vec<_> = registry
                        .list()
                        .into_iter()
                        .filter(|record| record.name == to)
                        .cloned()
                        .collect();
                    if matches.len() != 1 {
                        anyhow::bail!("target name is missing or ambiguous");
                    }
                    Ok((sender, matches[0].clone()))
                })?;
                let (sender, recipient) = snapshot;
                ensure_routable(cp, &sender, caller_id, Some(epoch))?;
                ensure_routable(
                    cp,
                    &recipient,
                    &recipient.model_id,
                    cp.shims.current_epoch(&recipient.model_id),
                )?;
                let recipient_epoch = cp
                    .shims
                    .current_epoch(&recipient.model_id)
                    .ok_or_else(|| anyhow::anyhow!("target is disconnected"))?;
                let recipient_lease = cp
                    .shims
                    .lease_if_epoch(&recipient.model_id, recipient_epoch)
                    .ok_or_else(|| anyhow::anyhow!("target epoch is stale"))?;

                // Only the local gates are taken. They serialise with this daemon's
                // stops, not with a one-shot command in another process.
                let gates = cp.lifecycle.gates(&[caller_id, &recipient.model_id]);
                let _guards = gates.try_lock_until(deadline)?;
                if !caller_lease.is_active() || !recipient_lease.is_active() {
                    anyhow::bail!("caller or target shim epoch is stale");
                }
                let (sender_now, recipient_now) = current_pair(cp, caller_id, &recipient.model_id)?;
                ensure_same_running_generation(&sender, &sender_now)?;
                ensure_same_running_generation(&recipient, &recipient_now)?;
                ensure_routable(cp, &sender_now, caller_id, Some(epoch))?;
                ensure_routable(
                    cp,
                    &recipient_now,
                    &recipient.model_id,
                    Some(recipient_epoch),
                )?;

                let principal =
                    CoordinatorPrincipal::from_authenticated_registry_record(&sender_now)?;
                let reply = ReplyPrincipal::from_authenticated_independent_shim(
                    recipient_now.model_id.clone(),
                )?;
                let record = {
                    let messaging = cp
                        .daemon()
                        .map_err(|not| not.saying("coordinator routing is not enabled"))?
                        .messaging();
                    let admission = messaging.admit();
                    let reservation = messaging
                        .lock_exchange()
                        .expect("exchange registry")
                        .reserve_coordinator_exchange(
                            &admission,
                            &principal,
                            &recipient_now.model_id,
                            reply,
                        )?;
                    let exchange_id = reservation.exchange_id().to_owned();
                    let record = messaging
                        .lock_journal()
                        .expect("message journal")
                        .append_pending(
                            &admission,
                            MessageDraft {
                                exchange_id,
                                sender_id: sender_now.model_id.clone(),
                                sender_name: sender_now.name.clone(),
                                recipient_id: recipient_now.model_id.clone(),
                                recipient_name: recipient_now.name.clone(),
                                direction: MessageDirection::CoordinatorToResident,
                                created_at_ms: proto::frame::now_ms(),
                                text,
                                native_context: None,
                            },
                        )?;
                    durable_record = Some(record.clone());
                    #[cfg(feature = "testing")]
                    if cp
                        .test_hooks
                        .take_coordinator_fault(CoordinatorFault::AfterMessageJournalAppend)
                    {
                        anyhow::bail!("injected failure after durable message append");
                    }
                    messaging
                        .lock_exchange()
                        .expect("exchange registry")
                        .commit_coordinator_exchange(&admission, reservation, &record.message_id)?;
                    record
                };
                #[cfg(feature = "testing")]
                if cp
                    .test_hooks
                    .take_coordinator_fault(CoordinatorFault::AfterExchangeCommit)
                {
                    crash_after_commit.set(true);
                    anyhow::bail!("injected crash after exchange commit");
                }
                project_message(cp, &record)?;
                #[cfg(feature = "testing")]
                if cp
                    .test_hooks
                    .take_coordinator_fault(CoordinatorFault::BeforeMessageDispatch)
                {
                    anyhow::bail!("injected pre-dispatch failure");
                }
                mark_dispatch_started(cp, &record.message_id)?;
                let message = cp_to_resident_message(&record);
                match recipient_lease.send_authorized_with_hook(
                    &message,
                    || {
                        if !caller_lease.is_active() || !recipient_lease.is_active() {
                            anyhow::bail!("caller or target shim epoch changed before dispatch");
                        }
                        if Instant::now() >= deadline {
                            anyhow::bail!("message outcome deadline elapsed before dispatch");
                        }
                        let (sender, target) =
                            current_pair(cp, caller_id, &recipient_now.model_id)?;
                        ensure_same_running_generation(&sender_now, &sender)?;
                        ensure_same_running_generation(&recipient_now, &target)?;
                        ensure_routable(cp, &sender, caller_id, Some(epoch))?;
                        ensure_routable(cp, &target, &recipient_now.model_id, Some(recipient_epoch))
                    },
                    || {},
                ) {
                    super::shims::ShimWrite::Sent => {
                        bytes_written = true;
                        #[cfg(feature = "testing")]
                        if cp
                            .test_hooks
                            .take_coordinator_fault(CoordinatorFault::AfterMessageSocketWrite)
                        {
                            anyhow::bail!("injected persistence ambiguity after socket write");
                        }
                        transition(cp, &record.message_id, MessageOutcome::TransportAccepted)?;
                    }
                    super::shims::ShimWrite::NotConnected => {
                        anyhow::bail!("target shim disconnected before dispatch");
                    }
                    super::shims::ShimWrite::Failed(error) => {
                        tracing::debug!(message_id = record.message_id, error = %error, "coordinator target transport refused message");
                        anyhow::bail!("target shim refused message transport: {error}");
                    }
                }
                record
            }
            MessageRequest::Reply { exchange_id, text } => {
                let epoch = caller_epoch.expect("caller epoch checked above");
                let sender = cp.registry.with(|registry| {
                    let sender = registry
                        .get(caller_id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("reply resident is not registered"))?;
                    if sender.execution.kind != ExecutionKind::Independent {
                        anyhow::bail!("native reply authority is not enabled");
                    }
                    Ok(sender)
                })?;
                let principal =
                    ReplyPrincipal::from_authenticated_independent_shim(sender.model_id.clone())?;
                let metadata = cp
                    .daemon()
                    .map_err(|not| not.saying("coordinator routing is not enabled"))?
                    .messaging()
                    .lock_exchange()
                    .expect("exchange registry")
                    .authorize_reply(&exchange_id, &principal)?;
                if metadata.recipient_id != sender.model_id {
                    anyhow::bail!("reply principal is not the bound recipient");
                }
                let recipient = cp.registry.with(|registry| {
                    registry
                        .get(&metadata.coordinator_id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("coordinator is no longer registered"))
                })?;
                ensure_routable(cp, &sender, caller_id, Some(epoch))?;
                ensure_routable(
                    cp,
                    &recipient,
                    &recipient.model_id,
                    cp.shims.current_epoch(&recipient.model_id),
                )?;
                let recipient_epoch = cp
                    .shims
                    .current_epoch(&recipient.model_id)
                    .ok_or_else(|| anyhow::anyhow!("coordinator is disconnected"))?;
                let sender_lease = cp
                    .shims
                    .lease_if_epoch(caller_id, epoch)
                    .ok_or_else(|| anyhow::anyhow!("caller shim epoch is stale"))?;
                let recipient_lease = cp
                    .shims
                    .lease_if_epoch(&recipient.model_id, recipient_epoch)
                    .ok_or_else(|| anyhow::anyhow!("coordinator shim epoch is stale"))?;
                // Only the local gates are taken. They serialise with this daemon's
                // stops, not with a one-shot command in another process.
                let gates = cp.lifecycle.gates(&[caller_id, &recipient.model_id]);
                let _guards = gates.try_lock_until(deadline)?;
                if !sender_lease.is_active() || !recipient_lease.is_active() {
                    anyhow::bail!("caller or coordinator shim epoch is stale");
                }
                let (sender_now, recipient_now) = current_pair(cp, caller_id, &recipient.model_id)?;
                ensure_same_running_generation(&sender, &sender_now)?;
                ensure_same_running_generation(&recipient, &recipient_now)?;
                ensure_routable(cp, &sender_now, caller_id, Some(epoch))?;
                ensure_routable(
                    cp,
                    &recipient_now,
                    &recipient.model_id,
                    Some(recipient_epoch),
                )?;
                let record = {
                    let messaging = cp
                        .daemon()
                        .map_err(|not| not.saying("coordinator routing is not enabled"))?
                        .messaging();
                    let admission = messaging.admit();
                    messaging
                        .lock_journal()
                        .expect("message journal")
                        .append_pending(
                            &admission,
                            MessageDraft {
                                exchange_id: metadata.exchange_id,
                                sender_id: sender_now.model_id.clone(),
                                sender_name: sender_now.name.clone(),
                                recipient_id: recipient_now.model_id.clone(),
                                recipient_name: recipient_now.name.clone(),
                                direction: MessageDirection::ResidentToCoordinator,
                                created_at_ms: proto::frame::now_ms(),
                                text,
                                native_context: None,
                            },
                        )?
                };
                durable_record = Some(record.clone());
                #[cfg(feature = "testing")]
                if cp
                    .test_hooks
                    .take_coordinator_fault(CoordinatorFault::AfterMessageJournalAppend)
                {
                    anyhow::bail!("injected failure after durable message append");
                }
                project_message(cp, &record)?;
                #[cfg(feature = "testing")]
                if cp
                    .test_hooks
                    .take_coordinator_fault(CoordinatorFault::BeforeMessageDispatch)
                {
                    anyhow::bail!("injected pre-dispatch failure");
                }
                mark_dispatch_started(cp, &record.message_id)?;
                let message = cp_to_resident_message(&record);
                match recipient_lease.send_authorized_with_hook(
                    &message,
                    || {
                        if !sender_lease.is_active() || !recipient_lease.is_active() {
                            anyhow::bail!(
                                "caller or coordinator shim epoch changed before dispatch"
                            );
                        }
                        if Instant::now() >= deadline {
                            anyhow::bail!("message outcome deadline elapsed before dispatch");
                        }
                        let (sender, target) =
                            current_pair(cp, caller_id, &recipient_now.model_id)?;
                        ensure_same_running_generation(&sender_now, &sender)?;
                        ensure_same_running_generation(&recipient_now, &target)?;
                        ensure_routable(cp, &sender, caller_id, Some(epoch))?;
                        ensure_routable(cp, &target, &recipient_now.model_id, Some(recipient_epoch))
                    },
                    || {},
                ) {
                    super::shims::ShimWrite::Sent => {
                        bytes_written = true;
                        #[cfg(feature = "testing")]
                        if cp
                            .test_hooks
                            .take_coordinator_fault(CoordinatorFault::AfterMessageSocketWrite)
                        {
                            anyhow::bail!("injected persistence ambiguity after socket write");
                        }
                        transition(cp, &record.message_id, MessageOutcome::TransportAccepted)?;
                    }
                    super::shims::ShimWrite::NotConnected => {
                        anyhow::bail!("coordinator shim disconnected before dispatch");
                    }
                    super::shims::ShimWrite::Failed(error) => {
                        tracing::debug!(message_id = record.message_id, error = %error, "coordinator reply transport refused message");
                        anyhow::bail!("coordinator shim refused message transport: {error}");
                    }
                }
                record
            }
        };
        Ok(record)
    })();
    let record = match result {
        Ok(record) => record,
        Err(error) => {
            let Some(record) = durable_record else {
                return Some(refused(error.to_string()));
            };
            #[cfg(feature = "testing")]
            if crash_after_commit.get() {
                tracing::error!(
                    message_id = record.message_id,
                    "simulated process crash after durable exchange commit"
                );
                return None;
            }
            if bytes_written {
                return Some(settle_after_dispatch_failure(
                    cp,
                    &record,
                    error.to_string(),
                ));
            }
            return Some(settle_before_dispatch_failure(
                cp,
                &record,
                error.to_string(),
            ));
        }
    };
    loop {
        if let Some(latest) = journal_get(cp, &record.message_id).ok().flatten() {
            if latest.outcome.terminal() {
                return Some(message_response(&latest));
            }
        }
        if Instant::now() >= deadline {
            #[cfg(feature = "testing")]
            let transition_failed = cp
                .test_hooks
                .take_coordinator_fault(CoordinatorFault::FailDeadlineUnknownTransition);
            #[cfg(not(feature = "testing"))]
            let transition_failed = false;
            if transition_failed {
                tracing::warn!(
                    message_id = record.message_id,
                    "injected failure settling coordinator message deadline"
                );
            } else if let Err(error) = transition(cp, &record.message_id, MessageOutcome::Unknown) {
                tracing::warn!(
                    message_id = record.message_id,
                    error = %error,
                    "could not persist coordinator message deadline outcome"
                );
            }
            if let Ok(Some(latest)) = journal_get(cp, &record.message_id) {
                if latest.outcome.terminal() {
                    return Some(message_response(&latest));
                }
                return Some(message_response_with_outcome(
                    &latest,
                    MessageOutcome::Unknown,
                    Some("no correlated harness outcome before the message deadline".into()),
                ));
            }
            return Some(message_response_with_outcome(
                &record,
                MessageOutcome::Unknown,
                Some("message outcome could not be read after its deadline".into()),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The residents a coordinator may address, in resident-id order: the whole
/// list when it fits one answer, and otherwise one page of it.
///
/// The whole list carries no `next`, so its response is exactly the shape a
/// shim built before pages existed reads. That shim rejects an unknown `next`,
/// so a page is sent only when the list is beyond the byte bound, where the
/// same list could not reach that shim at all.
///
/// The id is the registry's key and never changes for a record, so the order
/// is fixed. The cursor is the last id a page carried, and the next page
/// starts at the first id after it, whether or not that record still exists:
/// a removed or added resident never makes a walk skip or repeat a resident
/// that was there throughout. The cursor grants nothing, because every tool
/// addresses a resident by name and takes the caller's identity from its
/// connection. An id holds only ASCII letters, digits, `_`, `.` and `-`, so it
/// passes through a tool argument unchanged.
fn list_residents(
    cp: &super::Cp,
    caller_id: &str,
    epoch: Option<u64>,
    after: Option<&str>,
) -> McpResponse {
    if let Err(error) = authenticated_coordinator(cp, caller_id, epoch) {
        return refused(error.to_string());
    }
    if after.is_some_and(|after| !valid_resident_cursor(after)) {
        return refused(
            "the after cursor is not one list_residents returned; list again without after",
        );
    }
    let page = cp.registry.with(|registry| {
        let mut rows: Vec<(String, ResidentSummary)> = registry
            .list()
            .into_iter()
            .filter(|record| after.is_none_or(|after| record.model_id.as_str() > after))
            .map(|record| (record.model_id.clone(), resident_summary(record)))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(resident_page(rows))
    });
    match page {
        Ok((residents, next)) => McpResponse::Residents { residents, next },
        Err(error) => refused(error.to_string()),
    }
}

fn resident_summary(record: &ResidentRecord) -> ResidentSummary {
    ResidentSummary {
        name: record.name.clone(),
        harness: record.harness,
        workspace_label: record
            .dir
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("workspace"))
            .to_string_lossy()
            .into_owned(),
        lifecycle: record.state.as_wire().into(),
        spawned: record.parent_id.is_some(),
    }
}

/// Returns every row in `rows`, already in id order, with no cursor when they
/// all fit the byte bound. Otherwise takes rows from the front while the page
/// and its cursor fit. The first row is always taken so that a walk makes
/// progress; names and workspace labels are bounded, so one row is far below
/// the bound.
fn resident_page(rows: Vec<(String, ResidentSummary)>) -> (Vec<ResidentSummary>, Option<String>) {
    let fits = |page: &[ResidentSummary], next: Option<&str>| {
        let text = crate::mcp::resident_page_text(page, next);
        serde_json::to_string(&text).map_or(usize::MAX, |encoded| encoded.len())
            <= crate::adapter::MAX_RESIDENT_PAGE_BYTES
    };
    let (ids, all): (Vec<String>, Vec<ResidentSummary>) = rows.into_iter().unzip();
    if fits(&all, None) {
        return (all, None);
    }
    let mut taken = 1;
    while taken < all.len() && fits(&all[..=taken], Some(&ids[taken])) {
        taken += 1;
    }
    let mut page = all;
    page.truncate(taken);
    (page, Some(ids[taken - 1].clone()))
}

/// A cursor is a resident id, so anything an id cannot be is refused.
fn valid_resident_cursor(cursor: &str) -> bool {
    !cursor.is_empty()
        && cursor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn authenticated_coordinator(
    cp: &super::Cp,
    caller_id: &str,
    epoch: Option<u64>,
) -> anyhow::Result<ResidentRecord> {
    let epoch = epoch.ok_or_else(|| anyhow::anyhow!("caller shim epoch is missing"))?;
    if cp.shims.registered_at(caller_id, epoch).is_none() {
        anyhow::bail!("caller shim epoch is stale");
    }
    cp.registry.with(|registry| {
        let record = registry
            .get(caller_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("coordinator is not registered"))?;
        if record.execution.kind != ExecutionKind::Independent || !record.capabilities.coordinator {
            anyhow::bail!("this tool is available only to an independent coordinator");
        }
        Ok(record)
    })
}

fn authenticated_reply_recipient(cp: &super::Cp, caller_id: &str, epoch: Option<u64>) -> bool {
    let Some(epoch) = epoch else { return false };
    if cp.shims.registered_at(caller_id, epoch).is_none() {
        return false;
    }
    let caller = cp
        .registry
        .with(|registry| Ok(registry.get(caller_id).cloned()));
    let Some(caller) = caller.ok().flatten() else {
        return false;
    };
    if caller.execution.kind != ExecutionKind::Independent
        || cp.daemon().is_ok_and(|daemon| {
            !daemon
                .retirement()
                .lock()
                .expect("retirement store")
                .permits_state_recreation(caller_id)
                .unwrap_or(false)
        })
        || cp.daemon().is_ok_and(|daemon| {
            daemon
                .messaging()
                .lock_journal()
                .expect("message journal")
                .participant_is_retired(caller_id)
                .unwrap_or(true)
        })
    {
        return false;
    }
    // Discovery is stable for the lifetime of an MCP session, and this result
    // only advertises the operation. `route_and_wait` still requires the exact
    // durable exchange binding and revalidates its coordinator before dispatch.
    true
}

fn ensure_routable(
    cp: &super::Cp,
    record: &ResidentRecord,
    id: &str,
    epoch: Option<u64>,
) -> anyhow::Result<()> {
    if record.execution.kind != ExecutionKind::Independent {
        anyhow::bail!("native resident route is not enabled");
    }
    if record.state != ResidentState::Running {
        anyhow::bail!("target is not running");
    }
    let epoch = epoch.ok_or_else(|| anyhow::anyhow!("target shim is disconnected"))?;
    if cp.shims.registered_at(id, epoch).is_none() {
        anyhow::bail!("target shim epoch is stale");
    }
    if cp.daemon().is_ok_and(|daemon| {
        !daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .permits_state_recreation(id)
            .unwrap_or(false)
    }) {
        anyhow::bail!("target is retired");
    }
    if cp.daemon().is_ok_and(|daemon| {
        daemon
            .messaging()
            .lock_journal()
            .expect("message journal")
            .participant_is_retired(id)
            .unwrap_or(true)
    }) {
        anyhow::bail!("target is retired");
    }
    Ok(())
}

fn current_pair(
    cp: &super::Cp,
    sender_id: &str,
    recipient_id: &str,
) -> anyhow::Result<(ResidentRecord, ResidentRecord)> {
    cp.registry.with(|registry| {
        let sender = registry
            .get(sender_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("sender disappeared"))?;
        let recipient = registry
            .get(recipient_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("recipient disappeared"))?;
        Ok((sender, recipient))
    })
}

fn ensure_same_running_generation(
    before: &ResidentRecord,
    after: &ResidentRecord,
) -> anyhow::Result<()> {
    if before.model_id != after.model_id
        || before.state_since != after.state_since
        || before.state != after.state
        || after.state != ResidentState::Running
    {
        anyhow::bail!("resident state or generation changed before delivery");
    }
    Ok(())
}

fn cp_to_resident_message(record: &MessageRecord) -> CpToShim {
    let request_id = record.message_id.clone();
    let text = format!(
        "[tunel-message:{}]\nMessage from {} (exchange {}):\n{}",
        record.message_id, record.sender_name, record.exchange_id, record.text
    );
    CpToShim::ResidentMessage {
        message_id: record.message_id.clone(),
        request_id,
        text,
    }
}

fn transition(
    cp: &super::Cp,
    message_id: &str,
    next: MessageOutcome,
) -> anyhow::Result<OutcomeTransitionResult> {
    let result = {
        // Retirement holds admission from capacity preflight through its
        // tombstone and outcome write. Every other outcome mutation uses the
        // same serialization, then releases admission before projection.
        let messaging = cp
            .daemon()
            .map_err(|not| not.saying("message journal unavailable"))?
            .messaging();
        let admission = messaging.admit();
        messaging
            .lock_journal()
            .expect("message journal")
            .transition_outcome(&admission, message_id, next, proto::frame::now_ms())?
    };
    #[cfg(feature = "testing")]
    if cp
        .test_hooks
        .take_coordinator_fault(CoordinatorFault::ProjectionAfterDurableOutcome)
    {
        tracing::warn!(
            message_id,
            "injected projection failure after durable coordinator outcome"
        );
        return Ok(result);
    }
    match journal_get(cp, message_id) {
        Ok(Some(record)) => {
            if let Err(error) = project_message(cp, &record) {
                tracing::warn!(
                    message_id,
                    error = %error,
                    "durable coordinator outcome awaits projection recovery"
                );
            }
        }
        Ok(None) => tracing::warn!(message_id, "durable coordinator message disappeared"),
        Err(error) => tracing::warn!(
            message_id,
            error = %error,
            "durable coordinator outcome could not be read for projection"
        ),
    }
    Ok(result)
}

/// Records durably that the text may be about to reach the recipient, just
/// before the first socket write and outside the shim writer, which ranks
/// after admission. Until this succeeds a crash leaves an entry recovery can
/// settle `refused`; after it, a crash leaves `unknown`. A failure here sends
/// nothing, and a second call for the same entry fails, so the marker also
/// refuses a second dispatch.
fn mark_dispatch_started(cp: &super::Cp, message_id: &str) -> anyhow::Result<()> {
    let messaging = cp
        .daemon()
        .map_err(|not| not.saying("message journal unavailable"))?
        .messaging();
    let admission = messaging.admit();
    messaging
        .lock_journal()
        .expect("message journal")
        .mark_dispatch_started(&admission, message_id)
}

fn settle_before_dispatch_failure(
    cp: &super::Cp,
    record: &MessageRecord,
    detail: String,
) -> McpResponse {
    if let Err(error) = transition(cp, &record.message_id, MessageOutcome::Refused) {
        tracing::warn!(
            message_id = record.message_id,
            error = %error,
            "could not durably settle coordinator message refusal"
        );
    }
    terminal_or_unknown(cp, record, detail)
}

fn settle_after_dispatch_failure(
    cp: &super::Cp,
    record: &MessageRecord,
    detail: String,
) -> McpResponse {
    if let Err(error) = transition(cp, &record.message_id, MessageOutcome::Unknown) {
        tracing::warn!(
            message_id = record.message_id,
            error = %error,
            "could not durably settle uncertain coordinator transport"
        );
    }
    terminal_or_unknown(cp, record, detail)
}

fn terminal_or_unknown(cp: &super::Cp, fallback: &MessageRecord, detail: String) -> McpResponse {
    if let Ok(Some(latest)) = journal_get(cp, &fallback.message_id) {
        if latest.outcome.terminal() {
            return message_response(&latest);
        }
        return message_response_with_outcome(&latest, MessageOutcome::Unknown, Some(detail));
    }
    message_response_with_outcome(fallback, MessageOutcome::Unknown, Some(detail))
}

fn journal_get(cp: &super::Cp, message_id: &str) -> anyhow::Result<Option<MessageRecord>> {
    cp.daemon()
        .map_err(|not| not.saying("message journal unavailable"))?
        .messaging()
        .lock_journal()
        .expect("message journal")
        .get(message_id)
}

fn project_message(cp: &super::Cp, record: &MessageRecord) -> anyhow::Result<()> {
    let projection = cp
        .daemon()
        .map_err(|not| not.saying("message journal unavailable"))?
        .messaging()
        .project();
    project_message_gated(cp, &projection, record)
}

/// A separate function lets retirement
/// serialize projection repair and trace unlink without recursively taking
/// the same mutex.
fn project_message_gated(
    cp: &super::Cp,
    projection_gate: &MessageProjectionGuard<'_>,
    record: &MessageRecord,
) -> anyhow::Result<()> {
    let messaging = cp
        .daemon()
        .map_err(|not| not.saying("message journal unavailable"))?
        .messaging();
    let projections = messaging
        .lock_journal()
        .expect("message journal")
        .projection_work()?
        .into_iter()
        .filter(|projection| projection.message_id == record.message_id)
        .collect::<Vec<_>>();
    #[cfg(feature = "testing")]
    cp.test_hooks.wait_on_coordinator_projection_barrier();
    for projection in projections {
        if !participant_may_be_projected(cp, &projection.participant_id)? {
            continue;
        }
        let channel = format!("trace/{}", projection.participant_id);
        let existing = cp
            .store
            .range(&channel, 0, u64::MAX)?
            .into_iter()
            .any(|frame| {
                frame.channel == channel
                    && frame.model_id.as_deref() == Some(projection.participant_id.as_str())
                    && frame.body.as_ref().is_some_and(|body| {
                        body["subtype"] == "coordinator_message"
                            && body["message_id"] == projection.message_id
                            && body["projection_id"] == projection.projection_id
                            && body["participant_id"] == projection.participant_id
                            && body["stage"]
                                == serde_json::to_value(projection.stage).unwrap_or_default()
                    })
            });
        if !existing {
            cp.record_marker(&projection.participant_id, projection_body(&projection))?;
        }
        messaging
            .lock_journal()
            .expect("message journal")
            .record_projection_receipt(
                projection_gate,
                &projection.message_id,
                &projection.participant_id,
                projection.stage,
                PROJECTION_RECEIPT_VERSION,
            )?;
    }
    Ok(())
}

/// Completes every missing stage for exchanges involving `retired_id`.
/// The journal's retirement tombstone excludes the retired side, so
/// only the surviving participant's work is projected and receipted.
pub(super) fn project_retired_survivors_gated(
    cp: &super::Cp,
    projection: &MessageProjectionGuard<'_>,
    retired_id: &str,
) -> anyhow::Result<()> {
    let Some(messaging) = cp.daemon().ok().map(DaemonParts::messaging) else {
        return Ok(());
    };
    let records = {
        let journal = messaging.lock_journal().expect("message journal");
        let mut seen = std::collections::BTreeSet::new();
        journal
            .projection_work()?
            .into_iter()
            .filter(|projection| {
                projection.sender_id == retired_id || projection.recipient_id == retired_id
            })
            .filter_map(|projection| {
                if seen.insert(projection.message_id.clone()) {
                    journal.get(&projection.message_id).ok().flatten()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    };
    for record in records {
        project_message_gated(cp, projection, &record)?;
    }
    Ok(())
}

fn projection_body(projection: &MessageProjection) -> serde_json::Value {
    let (coordinator_id, coordinator_name) = match projection.direction {
        MessageDirection::CoordinatorToResident => {
            (projection.sender_id.clone(), projection.sender_name.clone())
        }
        MessageDirection::ResidentToCoordinator => (
            projection.recipient_id.clone(),
            projection.recipient_name.clone(),
        ),
    };
    serde_json::json!({
        "type":"tunel",
        "subtype":"coordinator_message",
        "message_id":projection.message_id,
        "projection_id":projection.projection_id,
        "participant_id":projection.participant_id,
        "exchange_id":projection.exchange_id,
        "sender_id":projection.sender_id,
        "sender_name":projection.sender_name,
        "recipient_id":projection.recipient_id,
        "recipient_name":projection.recipient_name,
        "direction":projection.direction,
        "timestamp_ms":projection.timestamp_ms,
        "text":projection.text,
        "stage":projection.stage,
        "coordinator_origin":CoordinatorOriginProjection {
            version: PROJECTION_ORIGIN_VERSION,
            coordinator_id,
            coordinator_name,
        },
    })
}

fn participant_may_be_projected(cp: &super::Cp, participant_id: &str) -> anyhow::Result<bool> {
    if !cp
        .registry
        .with(|registry| Ok(registry.get(participant_id).is_some()))?
    {
        return Ok(false);
    }
    if let Some(retirement) = cp.daemon().ok().map(DaemonParts::retirement) {
        if !retirement
            .lock()
            .expect("retirement store")
            .permits_state_recreation(participant_id)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn reconcile(cp: &super::Cp) -> anyhow::Result<()> {
    reconcile_at(cp, proto::frame::now_ms())
}

pub(super) fn reconcile_at(cp: &super::Cp, now_ms: u64) -> anyhow::Result<()> {
    let Some(messaging) = cp.daemon().ok().map(DaemonParts::messaging) else {
        return Ok(());
    };
    {
        // Retirement preflights the bounded journal while holding this gate
        // through its tombstone and outcome settlement. Deadline
        // reconciliation changes that same serialized shape, so it may run
        // only before or after the complete retirement sequence.
        let admission = messaging.admit();
        messaging
            .lock_journal()
            .expect("message journal")
            .reconciliation_work(&admission, now_ms)?;
    }
    let records = {
        // A pending row is used only for projection. It contains no dispatch
        // token, and this function never writes text to a shim.
        let journal = messaging.lock_journal().expect("message journal");
        let mut seen = std::collections::BTreeSet::new();
        journal
            .projection_work()?
            .into_iter()
            .filter_map(|projection| {
                if seen.insert(projection.message_id.clone()) {
                    journal.get(&projection.message_id).ok().flatten()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    };
    for record in records {
        project_message(cp, &record)?;
    }
    Ok(())
}

pub(super) fn accept_outcome(
    cp: &super::Cp,
    model_id: &str,
    epoch: Option<u64>,
    message_id: &str,
    request_id: &str,
    outcome: ResidentMessageOutcome,
) -> anyhow::Result<()> {
    // The sender holds this same gate through its socket write and durable
    // TransportAccepted transition. The recipient shim can report immediately
    // after reading the bytes, so serializing this small journal update behind
    // that transition keeps a valid fast result from being dropped as an
    // illegal Pending -> HarnessAccepted jump. This does not wait on the
    // harness, it runs only after the harness has produced its result.
    let gate = cp.lifecycle.gate(model_id);
    let _guard: super::LocalClaim<'_> = gate.lock();
    let epoch = epoch.ok_or_else(|| anyhow::anyhow!("message outcome has no shim epoch"))?;
    if cp.shims.registered_at(model_id, epoch).is_none() {
        anyhow::bail!("message outcome came from a stale shim epoch");
    }
    if message_id != request_id {
        anyhow::bail!("message outcome correlation does not match the exact message id");
    }
    let record =
        journal_get(cp, message_id)?.ok_or_else(|| anyhow::anyhow!("unknown message id"))?;
    if record.recipient_id != model_id {
        anyhow::bail!("message outcome came from a non-recipient resident");
    }
    let next = match outcome {
        ResidentMessageOutcome::HarnessAccepted => MessageOutcome::HarnessAccepted,
        ResidentMessageOutcome::Delivered => MessageOutcome::Delivered,
        ResidentMessageOutcome::Refused { .. } => MessageOutcome::Refused,
    };
    transition(cp, message_id, next)?;
    Ok(())
}

/// The detail returned to a sender when the recipient's harness accepted the
/// text but has no read confirmation. It states exactly what is known, so the
/// sending model does not treat the missing confirmation as a failure and
/// send again.
const DELIVERED_DETAIL: &str = "delivered to the session; Claude does not confirm it read it";

fn message_response(record: &MessageRecord) -> McpResponse {
    debug_assert!(record.outcome.terminal());
    let detail = match record.outcome {
        MessageOutcome::Delivered => Some(DELIVERED_DETAIL.to_owned()),
        MessageOutcome::Pending
        | MessageOutcome::TransportAccepted
        | MessageOutcome::HarnessAccepted
        | MessageOutcome::Refused
        | MessageOutcome::Unknown => None,
    };
    message_response_with_outcome(record, record.outcome, detail)
}

fn message_response_with_outcome(
    record: &MessageRecord,
    outcome: MessageOutcome,
    detail: Option<String>,
) -> McpResponse {
    debug_assert!(outcome.terminal());
    McpResponse::CoordinatorMessage {
        outcome,
        exchange_id: Some(record.exchange_id.clone()),
        message_id: Some(record.message_id.clone()),
        detail,
    }
}

fn refused(detail: impl Into<String>) -> McpResponse {
    McpResponse::CoordinatorMessage {
        outcome: MessageOutcome::Refused,
        exchange_id: None,
        message_id: None,
        detail: Some(detail.into()),
    }
}

fn send_response(
    cp: &super::Cp,
    caller_id: &str,
    epoch: Option<u64>,
    request_id: &str,
    response: McpResponse,
) {
    let Some(epoch) = epoch else { return };
    let Some(lease) = cp.shims.lease_if_epoch(caller_id, epoch) else {
        return;
    };
    let _ = lease.send_authorized_with_hook(
        &CpToShim::McpResponse {
            request_id: request_id.to_owned(),
            response,
        },
        || {
            if cp.shims.registered_at(caller_id, epoch).is_none() {
                anyhow::bail!("caller epoch changed before MCP response");
            }
            Ok(())
        },
        || {},
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::lifecycle_claims::Lifecycle;
    use crate::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
    use crate::message_journal::MessageDraft;
    use crate::registry::{Registry, ResidentRecord};
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    struct TestLauncher;

    impl ResidentLauncher for TestLauncher {
        fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
            Ok(())
        }

        fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
            Ok(StopOutcome::NotFound)
        }

        fn liveness(&self, _unit: &str) -> Liveness {
            Liveness::Alive
        }

        fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn test_record(model_id: &str, name: &str, dir: &Path) -> ResidentRecord {
        ResidentRecord {
            model_id: model_id.into(),
            unit: format!("unit-{model_id}"),
            dir: dir.into(),
            mandate_path: dir.join("agents/mandate.md"),
            session_id: Some(format!("session-{model_id}")),
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 1,
            state_since: 1,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::Codex,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: name.into(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: model_id == "coordinator",
                can_spawn: false,
            },
            execution: Default::default(),
        }
    }

    #[test]
    fn correlated_outcome_waits_for_transport_transition_after_socket_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::testing::CpBuilder::new(dir.path()).config();
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .insert(test_record("coordinator", "Planner", dir.path()))
            .unwrap();
        registry
            .insert(test_record("worker", "Implementer", dir.path()))
            .unwrap();
        drop(registry);

        let cp = crate::testing::CpBuilder::new(dir.path())
            .launcher(Arc::new(TestLauncher))
            .bind();
        let _worker = crate::testing::connect_shim(&cp, "worker");
        let epoch = cp.shims.current_epoch("worker").unwrap();
        let message = {
            let messaging = cp.daemon().unwrap().messaging();
            let admission = messaging.admit();
            messaging
                .lock_journal()
                .unwrap()
                .append_pending(
                    &admission,
                    MessageDraft {
                        exchange_id: "exchange-race-1".into(),
                        sender_id: "coordinator".into(),
                        sender_name: "Planner".into(),
                        recipient_id: "worker".into(),
                        recipient_name: "Implementer".into(),
                        direction: MessageDirection::CoordinatorToResident,
                        created_at_ms: proto::frame::now_ms(),
                        text: "accepted as soon as the shim receives it".into(),
                        native_context: None,
                    },
                )
                .unwrap()
        };

        // The route worker holds this gate from its socket write until it
        // records transport-accepted. A very fast harness can report its
        // correlated result within that interval.
        let gate = cp.lifecycle.gate("worker");
        let guard = gate.lock();
        let (started_tx, started_rx) = mpsc::channel();
        let worker_cp = Arc::clone(&cp);
        let message_id = message.message_id.clone();
        let outcome_thread = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            accept_outcome(
                &worker_cp,
                "worker",
                Some(epoch),
                &message_id,
                &message_id,
                ResidentMessageOutcome::HarnessAccepted,
            )
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        mark_dispatch_started(&cp, &message.message_id).unwrap();
        transition(&cp, &message.message_id, MessageOutcome::TransportAccepted).unwrap();
        drop(guard);

        outcome_thread.join().unwrap().unwrap();
        let final_record = journal_get(&cp, &message.message_id).unwrap().unwrap();
        assert_eq!(final_record.outcome, MessageOutcome::HarnessAccepted);
    }

    #[test]
    fn sorted_resident_gates_expire_before_the_relay_deadline() {
        let lifecycle = Lifecycle::new(
            #[cfg(feature = "testing")]
            Default::default(),
        );
        let gate = lifecycle.gate("worker");
        let held = gate.lock();
        let gates = lifecycle.gates(&["worker"]);
        let started = Instant::now();
        let error = gates
            .try_lock_until(started + Duration::from_millis(40))
            .expect_err("a busy lifecycle gate cannot consume the MCP relay timeout");
        assert!(error.to_string().contains("gate remained busy"));
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(held);
    }
}

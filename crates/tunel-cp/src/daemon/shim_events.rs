//! What a shim connection reports: the handler for each message, the
//! clean-exit announcement and the test entry points that reach them.

use super::resident_ops;
use super::shims::Shims;
use super::{coordinator, frame, Cp};
use crate::adapter::ShimToCp;
use crate::lifecycle;
use crate::registry::ResidentState;
use proto::payload::{ResidentExited, ServerPayload as _, RESIDENT_EXITED};
use std::sync::Arc;

impl Cp {
    /// Passes the daemon a message the way a shim connection does, for a test
    /// of how `on_shim_message` handles it. Tests that called the handler
    /// directly, bypassing this entry point, once missed an adapter message
    /// that was decoded and then ignored, while every test of the handler it
    /// should have reached passed.
    #[cfg(feature = "testing")]
    pub fn deliver_shim_message(self: &Arc<Self>, msg: ShimToCp) -> anyhow::Result<()> {
        self.on_shim_message(msg, None, false)
    }

    /// Enters a registry transaction, signals that it has, and stays in it
    /// until the caller drops the release channel. Every other writer waits
    /// behind it, which lets a test choose the order in which two concurrent
    /// writers reach the registry. `testing::hold_registry_lock` is its only
    /// caller.
    #[cfg(feature = "testing")]
    pub fn hold_registry(
        &self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) -> anyhow::Result<()> {
        self.registry.with(|_registry| {
            let _ = entered.send(());
            // `Err` means the sender was dropped, which is the release signal.
            let _ = release.recv();
            Ok(())
        })
    }

    /// Promotes a record on a harness message, unless the connection the
    /// message arrived on registered before the record's current state was
    /// written.
    ///
    /// A stop writes `Stopped` and `state_since` together, so a connection
    /// that registered before that time belongs to the process the stop
    /// killed, and its message was already buffered before the kill. Acting on
    /// it would undo a stop the operator saw complete, and `stopped` is the
    /// state that authorizes an irreversible `forget`.
    ///
    /// The lifecycle table does not record registration time: it receives an
    /// event and a state, never the connection the event came from. The time
    /// is compared here, inside the transaction, because a check made before
    /// entering it would be a check-then-act race against the lock that
    /// orders the writes.
    ///
    /// The three states a kill leaves are guarded: `Stopped` and `HandedOff`,
    /// which a confirmed kill writes, and `Starting`, which a declared restart
    /// leaves for the relaunched harness to promote. A restarted `Starting`
    /// and a newly launched one are byte-identical on the record (`apply`
    /// clears `reason` on every state write and `RestartDeclared` carries
    /// none), so the registration time, which is not on the record, is the
    /// only thing that distinguishes them. [`Cp::promote_within`] documents
    /// the ordering that lets this guard leave every first promotion working,
    /// and the one assumption it depends on.
    ///
    /// Guarding a state does not hold a record in it, because a connection
    /// that registered *after* the timestamp is fresh and still promotes. That
    /// is how a state written without a kill is left: a resident whose peer
    /// could not be read is recorded `Stopped` while alive, and only its
    /// shim's reconnect promotes it again.
    ///
    /// Returns the state left and its `state_since`, for the caller that must
    /// release requests made under that state. Returns `None` when nothing
    /// changed, whether this rule or the lifecycle table refused.
    pub(crate) fn promote_if_fresh(
        &self,
        model_id: &str,
        epoch: Option<u64>,
    ) -> anyhow::Result<Option<(ResidentState, u64)>> {
        let shims = &self.shims;
        self.registry
            .with(|registry| Self::promote_within(registry, shims, model_id, epoch))
    }

    /// The rule of [`Cp::promote_if_fresh`], for a caller already inside a
    /// registry transaction with its own writes to make in it.
    ///
    /// It reads the connection table inside that transaction, the only place
    /// in this crate that does. `lock_order.rs` allows the connection table
    /// inside a registry transaction, and no `Shims` operation reaches the
    /// registry, so this order cannot form a cycle.
    ///
    /// **`shims` is a parameter, not `self.shims`, deliberately.** An
    /// associated function that takes exactly the two tables it uses states
    /// its reach in its signature, where a reviewer reads it and a rename
    /// cannot widen it. A method would bring all of `Cp` into the transaction,
    /// which is how a closure once came to hold state it should not have.
    /// `scripts/check-registry-closures.mjs` is the gate that caught that, and
    /// it cannot distinguish a deliberate exception from an accident, so this
    /// function gives it nothing to distinguish.
    ///
    /// **`Starting` is guarded, and the write ordering makes that safe.** Every
    /// writer of `Starting` sets `state_since` before anything that could
    /// register a shim under it exists: `Registry::reserve` and both
    /// `Launched` sites write the record and *then* call `launcher.launch`,
    /// and an interrupt's `RestartDeclared` (or the `touch_state` used when
    /// the lifecycle had no state to write) writes before the kill that
    /// precedes the relaunch. A connection's own time is recorded in
    /// `Shims::register`, on its first *message*, which is later still. So a
    /// newly launched shim has `registered_at > state_since` and promotes.
    /// Only a connection of the process a restart killed has an older time,
    /// and refusing that one is the purpose. The comparison is strict, so
    /// equal milliseconds count as fresh.
    ///
    /// **It assumes the wall clock does not step backwards** between the
    /// record's timestamp and the connection's. Both come from `now_ms`, which
    /// is `SystemTime` and not monotonic, and another process often writes the
    /// record. A backwards step across a launch would leave a live resident's
    /// row showing *starting* for the rest of its life (from `Starting`, both
    /// `Swept` and `StartupDeadlinePassed` return `Stay` for a unit the
    /// launcher finds alive, so nothing promotes it), while its trace, chat
    /// and stop keep working. This assumption is documented, not defended,
    /// and deliberately not handled by checking again: `registered_at` is
    /// recorded once and a `Stay` changes no `state_since`, so every repeated
    /// check would compare the same two numbers, at the cost of a registry
    /// file lock and parse per message.
    fn promote_within(
        registry: &mut crate::registry::Registry,
        shims: &Shims,
        model_id: &str,
        epoch: Option<u64>,
    ) -> anyhow::Result<Option<(ResidentState, u64)>> {
        // The state being left, and the timestamp that dates every request made
        // under it, are read in the same transaction as the write. A second
        // transaction could read a value that a later writer had already
        // changed.
        let left = registry.get(model_id).map(|r| (r.state, r.state_since));
        if let (Some((state, state_since)), Some(epoch)) = (left, epoch) {
            // A current epoch always has a registration time. `None` means the
            // connection has already been replaced or dropped, which is even
            // weaker evidence, so it counts as stale rather than fresh.
            let registered_at = shims.registered_at(model_id, epoch);
            let stale = matches!(
                state,
                ResidentState::Stopped | ResidentState::HandedOff | ResidentState::Starting
            ) && registered_at.is_none_or(|at| at < state_since);
            if stale {
                return Ok(None);
            }
        }
        let moved = registry.apply(model_id, &lifecycle::Event::HarnessSpoke)?;
        Ok(moved.and(left))
    }

    /// Handles one shim message. `epoch` identifies the connection, so a
    /// message from a connection already replaced is rejected.
    pub(super) fn on_shim_message(
        self: &Arc<Self>,
        msg: ShimToCp,
        epoch: Option<u64>,
        first_harness_message: bool,
    ) -> anyhow::Result<()> {
        match msg {
            // A `Hello` identifies the shim and is not evidence that the
            // harness is running, so it promotes nothing.
            ShimToCp::Hello { model_id } => {
                self.drain_spawn_outcome_notices(&model_id);
            }
            ShimToCp::SpawnOutcomeAck {
                model_id,
                operation_id,
            } => self.acknowledge_spawn_outcome(&model_id, &operation_id),
            ShimToCp::GrantOutcomeAck {
                model_id,
                operation_id,
            } => self.acknowledge_grant_outcome(&model_id, &operation_id),
            // Added to the resident's row when the map is published, never
            // published from here. At least one harness sends this several
            // times in one turn, and a publish for each would send a control
            // frame for every model request a resident makes.
            ShimToCp::ContextUsage {
                model_id,
                used,
                window,
                pct,
                threshold_pct,
            } => self.trace.note_context_usage(
                &model_id,
                crate::daemon::trace::ContextReading {
                    used,
                    window,
                    pct,
                    threshold_pct,
                },
            ),
            ShimToCp::CompactOutcome {
                model_id,
                nonce,
                ok,
                busy,
                detail,
            } => self.on_compact_outcome(model_id, nonce, ok, busy, detail),
            // Stored and added to the resident's row inside
            // `publish_models_if_changed`, as a context reading is, but
            // published as soon as it changes rather than at the next
            // heartbeat. The value is shown twice on the operator's screen (the
            // session's banner and a line in the list), and a switch the
            // operator just requested would otherwise take up to a whole
            // interval to appear. Repeated reports cost little: one harness
            // reports the same name every turn, and `note_harness_model`
            // returns `false` for a report that changed nothing.
            ShimToCp::HarnessModelState {
                model_id,
                harness_model,
                available,
                entries,
            } => {
                let changed = self.trace.note_harness_model(
                    &model_id,
                    crate::daemon::trace::HarnessModelReport {
                        harness_model,
                        available,
                        entries,
                    },
                );
                if changed {
                    self.publish_models_now();
                }
            }
            ShimToCp::HarnessModelOutcome {
                model_id,
                nonce,
                ok,
                busy,
                detail,
            } => self.on_harness_model_outcome(model_id, nonce, ok, busy, detail),
            ShimToCp::SessionStarted {
                model_id,
                session_id,
                authority_generation,
                authority_revision,
                resolved_sandbox,
            } => {
                // A harness reporting its session has produced output, so the
                // lifecycle treats it as proof of liveness and corrects the
                // record's state. A record already running keeps its
                // `state_since`. The promotion goes through the
                // registration-time check, because a process a stop has already
                // killed can still have this message buffered on its socket.
                //
                // The session id is written in every case, regardless of the
                // promotion check, in the same registry transaction. It names
                // the transcript this resident was working in, which a later
                // pick-up or resume needs, and a stop is exactly when it
                // becomes needed. Only the *state* must not be changed by a
                // message from before a stop.
                #[cfg(feature = "testing")]
                self.test_hooks
                    .grant_gate("session-started-before-atomic-registration");
                let shims = &self.shims;
                let authority_policy_attested = self.launcher.attests_authority_policy();
                let promoted = self.registry.with(|registry| {
                    registry.set_session_id(&model_id, &session_id)?;
                    // The registration counts only when it comes from the
                    // connection currently registered for this resident. In
                    // particular, a direct test delivery with no authenticated
                    // epoch, or a replaced shim, can never make a policy
                    // effective.
                    if let (Some(epoch), Some(generation), Some(revision), Some(sandbox)) = (
                        epoch,
                        authority_generation.clone(),
                        authority_revision.clone(),
                        resolved_sandbox.clone(),
                    ) {
                        if authority_policy_attested
                            && shims.registered_at(&model_id, epoch).is_some()
                        {
                            registry.register_authority(
                                &model_id,
                                &generation,
                                &revision,
                                sandbox,
                            )?;
                        }
                    }
                    Self::promote_within(registry, shims, &model_id, epoch)
                })?;
                if first_harness_message {
                    if let Some((ResidentState::Starting, stamped)) = promoted {
                        self.drop_pending_approvals_asked_before(&model_id, stamped);
                    }
                    // The serve loop leaves `SessionStarted`'s promotion to
                    // this arm, so the first harness message's remaining steps
                    // run here: after the single registry write, and before any
                    // session work can append a trace record, which keeps the
                    // held period ahead of the new records.
                    self.drain_owed(&model_id);
                }
                #[cfg(feature = "testing")]
                self.test_hooks.grant_gate("session-authority-registered");
                if let (Some(epoch), Some(generation), Some(revision), Some(sandbox)) = (
                    epoch,
                    authority_generation,
                    authority_revision,
                    resolved_sandbox,
                ) {
                    if authority_policy_attested
                        && self.shims.registered_at(&model_id, epoch).is_some()
                    {
                        self.finish_write_grant_registration(
                            &model_id,
                            &generation,
                            &revision,
                            sandbox,
                        );
                        self.drain_grant_outcome_notices(&model_id);
                    }
                }
                self.drain_spawn_outcome_notices(&model_id);
            }
            ShimToCp::Trace { model_id, record } => {
                let record = self.native_delegation_record(&model_id, record)?;
                let record = crate::trace_images::without_images(record);
                if let Err(err) = self.record_trace(&model_id, record) {
                    tracing::warn!(model_id, error = %err, "a resident's trace could not be stored");
                }
            }
            ShimToCp::NativeEvent { model_id, envelope } => {
                self.on_native_event(&model_id, envelope, epoch)?;
            }
            ShimToCp::ApprovalRequested { model_id, request } => {
                // The harness is blocked until this is answered, so a failure
                // here is never silent: `on_approval_requested` answers the
                // resident itself before returning an error.
                if let Err(err) = self.on_approval_requested(model_id.clone(), *request) {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a resident's approval request could not be put to the operator"
                    );
                }
            }
            ShimToCp::ApprovalWithdrawn {
                model_id,
                request_id,
            } => {
                // Nothing is written back to the harness, because the
                // withdrawal comes from the harness. `withdraw_approval` does
                // nothing for a request that is not held, which makes a
                // duplicate safe: the same withdrawal can arrive once for the
                // request and again when the turn ends.
                self.withdraw_approval(&model_id, &request_id);
            }
            // The three messages used by a harness whose history arrives over
            // this socket. Nothing is written to the trace until the period is
            // complete (see `on_held_item`).
            ShimToCp::Held {
                model_id,
                turn_id,
                item,
                at,
            } => {
                let item = if matches!(
                    item["type"].as_str(),
                    Some("subAgentActivity" | "collabAgentToolCall")
                ) {
                    let session = self.registry.with(|registry| {
                        Ok(registry
                            .get(&model_id)
                            .and_then(|r| r.session_id.clone()))
                    }).unwrap_or_else(|error| {
                        tracing::warn!(%model_id, %error, "held native delegation session unavailable");
                        None
                    });
                    let record =
                        serde_json::json!({"threadId":session,"turnId":turn_id,"item":item});
                    let typed = self.native_delegation_record(&model_id, record)?;
                    // The original item id and type, and the held turn and time,
                    // are kept for the import cursor. Only the child payload is
                    // removed.
                    typed["raw"]["item"].clone()
                } else {
                    item
                };
                self.on_held_item(model_id, turn_id, item, at);
            }
            ShimToCp::HeldDone { model_id } => {
                self.on_held_done(&model_id);
            }
            ShimToCp::TurnCompleted { model_id, turn_id } => {
                // The lower bound for the next import, and the only identifier
                // shared by the live session and the resumed one. It is
                // recorded as each turn ends rather than when the session ends,
                // because a session may end without a chance to write anything:
                // a stop sends SIGKILL to the shim.
                if let Err(err) = self
                    .registry
                    .with(|registry| registry.set_last_seen_turn_id(&model_id, &turn_id))
                {
                    // This costs a duplicate on the next pick-up, never a loss:
                    // the turn is imported again because nothing recorded that
                    // it was observed.
                    tracing::warn!(
                        model_id,
                        turn_id,
                        error = %err,
                        "a turn this tunnel watched to its end could not be recorded as watched"
                    );
                }
                // The shim sends this only after the app-server's own
                // `turn/completed`, on the same ordered adapter stream that
                // carried every item record of that turn, and the trace keeps
                // that boundary too. Another worker records a delivered prompt
                // after its socket write, so in a fast turn both the reasoning
                // records and this end marker can precede the prompt echo. The
                // phone needs the marker to tell that completed turn apart from
                // reasoning that finished while the current turn is still
                // running.
                if let Err(err) = self.record_marker(
                    &model_id,
                    serde_json::json!({
                        "type": "tunel",
                        "subtype": "codex_turn_completed",
                        "turn_id": turn_id,
                    }),
                ) {
                    // The import bound written above still prevents history
                    // loss or a duplicate. This marker is best-effort, like the
                    // other control-plane bookkeeping markers.
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a completed Codex turn could not be marked in the trace"
                    );
                }
            }
            ShimToCp::Exited { model_id, code } => {
                let announced = self.announce_exit(&model_id, code, epoch);
                // The drain runs after `announce_exit` releases the gate,
                // because the drain takes the same gate. A clean exit is the
                // most common way a session ends and is recorded in this
                // process, so its mark should not wait for a reconciliation
                // pass to reach the phone.
                self.drain_owed(&model_id);
                announced?;
            }
            ShimToCp::McpRequest {
                model_id,
                request_id,
                request,
            } => {
                resident_ops::handle_mcp_request(self, &model_id, epoch, &request_id, request);
            }
            ShimToCp::ResidentMessageOutcome {
                model_id,
                message_id,
                request_id,
                outcome,
            } => {
                // Disk notices use the same harness delivery path, without a
                // coordinator exchange and without launch or stop authority.
                if message_id.starts_with("disk-warning:") {
                    self.disk_notice_outcome(&model_id, &message_id, &request_id, epoch, &outcome);
                    return Ok(());
                }
                if let Err(error) = coordinator::accept_outcome(
                    self,
                    &model_id,
                    epoch,
                    &message_id,
                    &request_id,
                    outcome,
                ) {
                    tracing::debug!(model_id, message_id, error = %error, "resident message outcome ignored");
                }
            }
        }
        Ok(())
    }

    /// Records and announces a harness's report of its own clean exit.
    ///
    /// It is separate from `on_shim_message` so that the drain that follows
    /// can take the model's gate after this function releases it.
    fn announce_exit(&self, model_id: &str, code: i32, epoch: Option<u64>) -> anyhow::Result<()> {
        // A clean exit is serialised with lifecycle intent from this process
        // and from one-shot commands, so it cannot write `Stopped` over a
        // handoff or resume.
        let gate = self.lifecycle.gate(model_id);
        let recorded = {
            let settling = gate.lock();
            let claim = settling.flock(&self.cfg.store_dir)?;

            // A stale epoch must not remove or stop the replacement
            // connection (see `Shims::drop_if_current`).
            if !self.shims.drop_if_current(model_id, epoch) {
                tracing::info!(
                    model_id,
                    "ignoring an exit notice from a connection this resident has already replaced"
                );
                return Ok(());
            }
            let state = self
                .registry
                .with(|registry| Ok(registry.get(model_id).map(|record| record.state)))?;
            if !matches!(
                state,
                Some(ResidentState::Running | ResidentState::Unreachable)
            ) {
                // The lifecycle table deliberately ignores an exit during
                // startup, a handoff, an already recorded stop, or
                // reconfiguration.
                return Ok(());
            }
            let recorded = self
                .apply_confirmed_owner_outcome(
                    &claim,
                    &lifecycle::Event::HarnessExited,
                    crate::native::NativeOwnerLifecycleOutcome::Failed,
                )?
                .is_some();
            if recorded {
                // The harness reported its own exit, so no request it made is
                // still awaited. A connection close alone is weaker evidence,
                // because the shim may be redialling.
                self.drop_pending_approvals(model_id);
            }
            recorded
        };
        if !recorded {
            return Ok(());
        }
        // The harness reported an exit code, so the frame carries it. The
        // other way a session ends, a connection closing without a report, has
        // no code and sends the explicit null that [`ResidentExited::code`] is
        // an `Option` for.
        self.publish(frame(
            "control",
            Some(model_id),
            RESIDENT_EXITED,
            ResidentExited {
                model_id: model_id.to_string(),
                code: Some(code),
            }
            .to_body(),
        ))?;
        // No push here: the push is sent with this transition's pending
        // `exited` mark, and the drain that follows writes both, once.
        Ok(())
    }
}

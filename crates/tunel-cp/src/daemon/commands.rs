//! Dispatches inbound tunnel frames onto bounded workers, and builds every
//! ack this control plane sends back for them.
//!
//! `dispatch` is the single entry point a frame from the tunnel reaches: it
//! validates and routes the kinds a device may send — the match arms below are
//! that list, and a count written here would be a second one that nothing
//! updates — answering capacity refusals inline and handing everything else to one of
//! [`super::MAX_INBOUND_WORKERS`] worker threads so a slow harness or a busy
//! registry cannot delay the reader loop that must keep servicing the
//! heartbeat and stop path. The frame builders below it, from
//! [`frame_for_ack`] to [`frame_for_busy_listing`], are what the phone and the
//! far side of the link actually parse — the `result` words are the wire
//! vocabulary, not refactorable prose.
//!
//! **Some of them are answered without being published, and that is a
//! property of the answer rather than a shortcut.** A `read` returns what is
//! inside one resident's working directory, and [`serve_read`] sends it as a
//! [`CpToTun::Direct`] — one device, nothing stored. A `usage_limits` is
//! answered the same way, by [`answer_usage`]: an account's state at one
//! moment belongs in no trace. So is a `launch_models`, by
//! `super::launch_models`: what a row offers is asked again on every open of
//! the launch picker. A `resolve_paths` is direct too: file-derived paths
//! belong only to the device that asked. Everything else here
//! publishes, which stores the frame in the control-channel log and broadcasts
//! it to every device subscribed to `control`; for file contents that would be
//! a permanent copy in the trace store and one phone's reading crossing every
//! other phone's link. The `approval_ack` is the one this file
//! does not build: it is emitted only from `approvals.rs`'s own ack path,
//! which owns the pending map the ack's words describe, so it is built there
//! from `proto::payload::ApprovalAck` and its vocabulary is documented beside
//! it.
//!
//! **Every body those builders send is a `proto::payload` type, never a
//! hand-written `serde_json::json!`.** The shape of an ack used to be stated
//! only by the one call site that happened to build it and the one cast that
//! happened to read it, and the two agreed by inspection: a field renamed,
//! dropped or added here reached the phone as a screen that rendered nothing,
//! with nothing between the two languages to notice. The kind each builder
//! stamps is the constant its own type declares rather than a string literal
//! written out again here, so a kind cannot be misspelled into one nothing
//! reads — but nothing in the type system pairs a kind with a shape, and the
//! tests are still what check that a builder put the right body under one.
//!
//! The envelope is untouched by that and stays a `Frame` with a JSON body.
//! These types are applied *above* rejoin only: the store cuts a large record
//! into `{"chunk": …}` pieces and replaces an oversized one with a marker,
//! underneath every kind, so a strict per-kind read anywhere on that path
//! rejects a piece — which is the defect where a large record was readable
//! after reopening a session and never live.
//!
//! **A signed command is read here from the bytes its signature covers, and
//! from nothing else.** [`signed_command`] parses the payload with the same
//! type `tunneld` used to accept the frame at the trust boundary, and this
//! second parse is not redundant: the link between the two processes is a
//! loopback socket with no authentication of its own, so neither may be the
//! only enforcer. What cannot be read is refused and recorded rather than
//! completed from the frame's unsigned routing fields — a target taken from
//! outside the signature is a signature over "stop something" authorising a
//! kill of whatever the envelope named.
//!
//! Every function here is a free function taking `cp: &Cp` (or `&Arc<Cp>`,
//! where a spawned worker needs its own owning clone), unlike
//! `approvals.rs`/`trace.rs`/`shims.rs`, which add `impl Cp` methods. None of
//! them opens a registry transaction directly — each reaches the registry
//! only through another `Cp` method (`stop_resident`, `resume_resident`,
//! `forget_resident`, `record_trace`, `list_dir`, `note_refusal`) that still
//! owns its own transaction — so this file adds no new site for
//! `scripts/check-registry-closures.mjs` to watch.

use std::collections::HashSet;
use std::sync::Arc;

use proto::action::{ApprovalTargetKind, SignedAction};
use proto::command::{Auth, CommandKind, Route};
use proto::frame::Frame;
use proto::link::{CpToTun, RefusalReason, RefusedCommand, TunToCp};
use proto::payload::{self, ServerPayload};

use super::approvals::DeviceAnswer;
use super::refusal::RefusalOutcome;
use super::{
    frame, Cp, StopMode, MAX_HISTORY_BYTES, MAX_HISTORY_FRAMES, MAX_INBOUND_WORKERS, MAX_TAIL_BYTES,
};

/// Routes one inbound tunnel message. Durable history and tail replies are
/// served inline; every other kind is validated here and handed to a bounded
/// worker thread so a slow harness or a busy registry cannot delay the
/// reader loop.
pub(crate) fn dispatch(cp: &Arc<Cp>, msg: TunToCp) -> anyhow::Result<()> {
    match msg {
        TunToCp::RangeRequest {
            device_id,
            channel,
            from_seq,
            to_seq,
            from_part,
            ask,
        } => {
            // Serve durable history in frame- and byte-bounded prefixes.
            let frames = cp.store.range_page(
                &channel,
                from_seq,
                to_seq,
                from_part,
                MAX_HISTORY_FRAMES,
                MAX_HISTORY_BYTES,
            )?;
            if let Some(last) = frames.last() {
                // More to fetch either when the range continues past this
                // page's last record, or when that last record is itself a
                // piece that has siblings after it still unsent.
                let mid_record = matches!((last.part, last.parts), (Some(p), Some(n)) if p + 1 < n);
                if last.seq + 1 < to_seq || mid_record {
                    tracing::debug!(
                        %channel,
                        from_seq,
                        to_seq,
                        through = last.seq,
                        "a history reply was paged"
                    );
                }
            }
            // `ask` is `tunneld`'s to read, not this daemon's: it goes back
            // exactly as it came, so the answer finds the connection that asked.
            cp.queue(CpToTun::History {
                device_id,
                channel,
                frames,
                ask,
            });
        }
        // `tunneld` refused a frame at the trust boundary and is telling us, so
        // that the refusal becomes a record in the operator's trace. The frame
        // itself is neither carried nor forwarded — the boundary whose job is
        // stopping a malformed command does not hand it one hop deeper — so
        // there is nothing here to act on and nothing to check: what arrives is
        // the fact that a command was refused, in words the boundary chose from
        // a closed set.
        //
        // `device_id` is deliberately dropped. A mark says what happened to a
        // session, not who did it, which is the convention every other record
        // in the trace follows.
        TunToCp::Refused {
            command,
            reason,
            model_id,
            nonce,
            device_id: _,
        } => {
            note_refusal(cp, model_id.as_deref(), command, reason, nonce.as_deref());
        }
        // An app is opened from a signed command, read from the bytes the
        // signature covers. The reservation is taken here, on the reader and
        // in arrival order, so a close or a newer open that arrives before the
        // worker runs still cancels this one.
        TunToCp::OpenApp {
            device_id,
            conn,
            frame,
            tunel_origin,
        } => {
            let Some(SignedAction::OpenApp(open)) =
                signed_command(cp, &device_id, &frame, CommandKind::OpenApp)
            else {
                return Ok(());
            };
            let generation = cp.apps.reserve(&open.screen);
            let Some(slot) = cp.take_worker_slot() else {
                tracing::warn!(
                    model_id = open.model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; an app was not opened"
                );
                // Answered with the refusal an app that could not start
                // already has, to the connection that opened it, so the
                // screen says so now instead of waiting out its deadline.
                cp.queue(CpToTun::AppRefused {
                    device_id,
                    conn,
                    nonce: open.nonce,
                    model_id: open.model_id,
                    path: open.path,
                    reason: proto::app::AppRefusal::StartFailed,
                    detail: None,
                });
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                open_app(&me, generation, device_id, conn, open, tunel_origin);
            });
        }
        // Unsigned: it only takes away what this device's signed open started.
        // Bookkeeping only on the reader; any stop it causes runs on a thread
        // of the supervisor's own, never here, where `stop_ack` is carried.
        TunToCp::CloseApp {
            device_id, frame, ..
        } => {
            match payload::CloseApp::from_body(
                frame.body.as_ref().unwrap_or(&serde_json::Value::Null),
            ) {
                Ok(close) => cp.apps.close(&close.screen),
                Err(err) => {
                    tracing::warn!(%device_id, error = %err, "a close_app could not be read; nothing was stopped")
                }
            }
        }
        // Bookkeeping only: the stop, if the grace passes, runs on a worker.
        TunToCp::ConnectionGone { conn } => cp.apps.connection_gone(conn),
        // The stop is handed to a thread of the supervisor's own.
        TunToCp::AppRelayFailed { port, reason } => {
            tracing::warn!(
                port,
                reason = reason.as_wire(),
                "tunneld could not relay an app; stopping it"
            );
            cp.apps.relay_failed(port);
        }
        TunToCp::TailRequest {
            device_id,
            channel,
            after_seq,
            tail,
            ask,
        } => {
            // Read what the channel holds before reading the tail itself,
            // so the span this reply leaves out is named from the store's
            // real low bound rather than assumed to begin at 1.
            let bounds = cp.store.seq_bounds(&channel)?;
            let top = bounds.map_or(0, |(_, hi)| hi);
            // A page's budget is spent from the oldest record of the tail
            // forward, so a tail of large records runs out partway and
            // stops short of the newest one — which is the part a phone
            // opens a session to read, and which would go missing with
            // nothing marking it, since the marker below names what is
            // older. Ask again for only as many records as actually fit.
            // That count is strictly smaller on each pass, so this settles
            // in a few reads and what comes back ends at the top of the
            // channel.
            let mut want = tail as usize;
            let mut frames = Vec::new();
            while want > 0 {
                frames = cp.store.tail_page(
                    &channel,
                    after_seq,
                    want,
                    MAX_HISTORY_FRAMES,
                    MAX_TAIL_BYTES,
                )?;
                let carried = records_in(&frames);
                let whole = frames.last().is_none_or(|last| {
                    last.seq >= top
                        && !matches!((last.part, last.parts), (Some(p), Some(n)) if p + 1 < n)
                });
                if whole || carried >= want {
                    break;
                }
                tracing::debug!(
                    %channel,
                    asked = want,
                    fits = carried,
                    "a tail did not reach the end of the channel; asking for fewer records"
                );
                want = carried;
            }
            let (missing_from, missing_to) = match bounds {
                None => (0, 0),
                Some((lo, hi)) => {
                    // The oldest sequence still worth offering: what the
                    // store actually holds, and never below what the
                    // subscribe said it already had.
                    let floor = lo.max(after_seq.saturating_add(1));
                    // One past the newest sequence this reply leaves out —
                    // the first record it carries, or, when it carries
                    // none, one past the newest the store holds.
                    let ceiling = frames.first().map_or(hi.saturating_add(1), |f| f.seq);
                    if floor < ceiling {
                        (floor, ceiling - 1)
                    } else {
                        // Nothing older exists. A span claimed for records
                        // that were never written is a marker the phone can
                        // never clear: every range request it invites comes
                        // back empty, because there is nothing to answer it
                        // with.
                        (0, 0)
                    }
                }
            };
            cp.queue(CpToTun::Tail {
                device_id,
                channel,
                frames,
                missing_from,
                missing_to,
                // Echoed unread, as the `History` arm does.
                ask,
            });
        }
        TunToCp::Inbound { device_id, frame } => return inbound(cp, device_id, frame),
    }
    Ok(())
}

/// Carries out one command a device sent, as `tunneld` forwarded it.
///
/// The kind is read through [`CommandKind::from_wire`] and its route through
/// [`CommandKind::spec`], so what this daemon carries out is the table's
/// `ControlPlane` rows and nothing else. A word that is not a command, and a
/// command the table routes elsewhere, are both refused to the device that
/// sent it, by its nonce: either was verified and spent at the boundary, and
/// ignoring it would leave the phone waiting out its deadline with nothing
/// said to anyone. The `match` below has no catch-all arm, so a kind added to
/// the table and not handled here does not compile.
///
/// Every arm runs on the reader and returns at once: anything that can block
/// is handed to a worker, and the stop arm never waits behind one.
fn inbound(cp: &Arc<Cp>, device_id: String, frame: Frame) -> anyhow::Result<()> {
    let Some(kind) = CommandKind::from_wire(&frame.kind) else {
        // A kind `tunneld` forwarded that is no command at all. Refused to the
        // device that sent it, so a signed command verified and spent at the
        // boundary is not then ignored with nothing said to anyone.
        tracing::warn!(
            kind = %frame.kind,
            %device_id,
            "a forwarded command has no handler here; refused"
        );
        refuse_request(cp, device_id, &frame.kind, refused_nonce(&frame));
        return Ok(());
    };
    if kind.spec().route != Route::ControlPlane {
        not_for_this_daemon(cp, device_id, &frame);
        return Ok(());
    }
    match kind {
        CommandKind::Stop => {
            // Everything that decides what this stop does is read from the
            // bytes the signature covers — the target above all, because the
            // target is what says which resident dies.
            let Some(SignedAction::Stop(stop)) =
                signed_command(cp, &device_id, &frame, CommandKind::Stop)
            else {
                // Refused, and recorded as refused. The second reading — some
                // other action — cannot arise, because the parse compared the
                // payload's own action against the kind this arm is for; were
                // it ever to, dropping the frame is the safe half of the
                // mistake.
                return Ok(());
            };
            let model_id = stop.model_id;
            let mode = stop_mode(stop.mode);
            // The nonce correlates acknowledgements; it is not replay defence.
            let nonce = stop.nonce;
            // Join duplicates before claiming scarce worker capacity.
            if join_stop_in_flight(cp, &model_id, mode, &nonce) {
                return Ok(());
            }
            // The reader returns to reading immediately; the stop and its
            // ack run on their own thread — one of a bounded number.
            let Some(slot) = cp.take_worker_slot() else {
                // Refuse immediately while the stop acknowledgement is timely.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many stops are already running; this one was not carried out"
                );
                // Release the in-flight mark because this stop will not run.
                let mut nonces = vec![nonce];
                nonces.extend(abandon_stop_in_flight(cp, &model_id, mode));
                for nonce in nonces {
                    if let Err(err) = cp.publish(frame_for_ack(&model_id, &nonce, "failed")) {
                        tracing::warn!(model_id, error = %err, "a refused stop could not be acked");
                    }
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                stop_and_ack(&me, model_id, mode, nonce)
            });
        }
        CommandKind::Compact => {
            // Read from the bytes the signature covers, exactly as a stop is:
            // the target above all, because the target is whose conversation
            // loses its detail.
            let Some(SignedAction::Compact(compact)) =
                signed_command(cp, &device_id, &frame, CommandKind::Compact)
            else {
                return Ok(());
            };
            // The reader returns to reading immediately; the write to the
            // resident's shim runs on its own thread, the shape `deliver_chat`
            // already has.
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal still acks, or the sheet waits on an
                // answer that will never come.
                //
                // `Failed` rather than `Refused`: `Refused` is the harness's own
                // word on that screen and the sentence beside it is the
                // harness's, while this is the server's. Dressing one as the
                // other would attribute a sentence to a model that never said
                // it.
                if let Err(err) = cp.publish(frame_for_compact_ack(
                    &compact.model_id,
                    &compact.nonce,
                    payload::CompactResult::Failed,
                    Some(super::COMMAND_BUSY),
                )) {
                    tracing::warn!(error = %err, "a refused compact could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                deliver_compact(&me, compact.model_id, compact.nonce)
            });
        }
        CommandKind::SetHarnessModel => {
            // Read from the bytes the signature covers, target included, for
            // the reason a compact is: the target is whose terms change.
            let Some(SignedAction::SetHarnessModel(set)) =
                signed_command(cp, &device_id, &frame, CommandKind::SetHarnessModel)
            else {
                return Ok(());
            };
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal still acks, or the sheet waits on an
                // answer that will never come.
                //
                // `Failed` rather than `Refused`, and the distinction is
                // sharper here than on a compact: `Refused` is this control
                // plane's own word for a model the resident does not offer,
                // and its sentence tells the operator something about their
                // session. This is the server saying it is busy, and dressing
                // one as the other would send them looking at the wrong thing.
                if let Err(err) = cp.publish(frame_for_harness_model_ack(
                    &set.model_id,
                    &set.nonce,
                    payload::HarnessModelResult::Failed,
                    Some(super::COMMAND_BUSY),
                )) {
                    tracing::warn!(error = %err, "a refused model switch could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                deliver_harness_model(&me, set.model_id, set.harness_model, set.nonce)
            });
        }
        CommandKind::ApprovalResponse => {
            // An approval grants a resident authority it does not otherwise
            // have, and the target decides which resident receives it — so it
            // is read from inside the signature, like every other field here.
            let Some(SignedAction::ApprovalResponse(answer)) =
                signed_command(cp, &device_id, &frame, CommandKind::ApprovalResponse)
            else {
                return Ok(());
            };
            if answer.target_kind == ApprovalTargetKind::WriteGrant {
                let model_id = answer.model_id;
                let request_id = answer.request_id;
                let nonce = answer.nonce;
                let decision = answer.decision;
                let Some((_, operation_id, _, _)) =
                    cp.approvals.write_grant_request(&model_id, &request_id)
                else {
                    let result = if cp.approvals.has_pending_request(&model_id, &request_id) {
                        "invalid"
                    } else {
                        "stale"
                    };
                    cp.publish_approval_ack(&model_id, &request_id, &nonce, result);
                    return Ok(());
                };
                let Some(slot) = cp.take_worker_slot() else {
                    cp.publish_approval_ack(&model_id, &request_id, &nonce, "busy");
                    return Ok(());
                };
                let me = cp.clone();
                std::thread::spawn(move || {
                    let _slot = slot;
                    let outcome =
                        me.approve_write_grant(&model_id, &request_id, &operation_id, &decision);
                    me.publish_approval_ack(&model_id, &request_id, &nonce, outcome);
                    if outcome == "pending" {
                        me.run_write_grant(&operation_id);
                    }
                });
                return Ok(());
            }
            if answer.target_kind != ApprovalTargetKind::HarnessPermission {
                // No signed subtype other than these two can answer a pending
                // harness prompt, and old/default phones remain permission-only.
                cp.publish_approval_ack(
                    &answer.model_id,
                    &answer.request_id,
                    &answer.nonce,
                    "invalid",
                );
                return Ok(());
            }
            if cp
                .approvals
                .write_grant_request(&answer.model_id, &answer.request_id)
                .is_some()
            {
                cp.publish_approval_ack(
                    &answer.model_id,
                    &answer.request_id,
                    &answer.nonce,
                    "invalid",
                );
                return Ok(());
            }
            let model_id = answer.model_id;
            let request_id = answer.request_id;
            let nonce = answer.nonce;
            let word = answer.decision;
            // An absent reply arrives as an empty one, which is what the
            // decision path already treats it as: both are an answer with no
            // words in it, and neither has anything to carry to the model.
            let reply = answer.reply.unwrap_or_default();
            // Kept apart from `reply` the whole way to the harness. A note
            // joined into the reply here would be taken apart again at `", "`
            // by the adapter that files each piece under the question whose
            // option it matches.
            let note = answer.note;
            let offered = answer.suggestion;
            // The reader returns to reading immediately; the write to the
            // resident's shim runs on its own thread — one of a bounded
            // number — so a harness that has stopped reading cannot hold
            // the link.
            let Some(slot) = cp.take_worker_slot() else {
                // Nothing was answered, so the request is still pending and
                // the same tap will work again.
                tracing::warn!(
                    model_id,
                    request_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; an approval decision was not carried out"
                );
                cp.publish_approval_ack(&model_id, &request_id, &nonce, "busy");
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                me.decide_and_ack(
                    model_id,
                    request_id,
                    nonce,
                    DeviceAnswer {
                        word,
                        reply,
                        note,
                        offered,
                    },
                );
            });
        }
        CommandKind::Chat => {
            // Chat is authenticated by the enrolled Noise session, not a
            // per-frame signature, and injects text into the live harness.
            let model_id = frame.model_id.clone().unwrap_or_default();
            // Read strictly, because this one writes into the operator's own
            // conversation. Under `unwrap_or_default` a body with no `text`
            // became an empty message that was delivered to the model and
            // then written to the trace as something the operator said — a
            // line nobody typed, with nothing anywhere reporting a fault.
            //
            // Unknown fields stay tolerated: only a *signed* payload rejects
            // those, where a field the signer wrote and the server ignored
            // changes the meaning of what was signed. Rejecting them here
            // would make every additive change to this body a version bump,
            // and a bump wedges the app until somebody force-closes it.
            //
            // Whether an *empty* string is deliverable is deliberately
            // unchanged. Present-and-a-string is the rule; what the operator
            // may send is not this round's question.
            let read_str = |field: &str| -> Result<String, RefusalReason> {
                match frame.body.as_ref().and_then(|b| b.get(field)) {
                    None => Err(RefusalReason::MissingField),
                    Some(v) => v
                        .as_str()
                        .map(str::to_string)
                        .ok_or(RefusalReason::WrongType),
                }
            };
            let text = match read_str("text") {
                Ok(t) => t,
                Err(reason) => {
                    note_refusal(cp, Some(&model_id), RefusedCommand::Chat, reason, None);
                    // A nonce that reads is a send the phone is waiting on,
                    // so it is told this one was not delivered. No reason:
                    // the phone has its own sentence for an undelivered chat.
                    if let Some(nonce) = read_str("nonce").ok().filter(|n| !n.is_empty()) {
                        if let Err(err) =
                            cp.publish(frame_for_chat_ack(&model_id, &nonce, false, None))
                        {
                            tracing::warn!(
                                model_id,
                                error = %err,
                                "a refused chat could not be acked"
                            );
                        }
                    }
                    return Ok(());
                }
            };
            // Preserve nonce so delayed acknowledgements match their send.
            let nonce = match read_str("nonce") {
                Ok(n) => n,
                Err(reason) => {
                    note_refusal(cp, Some(&model_id), RefusedCommand::Chat, reason, None);
                    return Ok(());
                }
            };
            let native_generation = match frame
                .body
                .as_ref()
                .and_then(|body| body.get("native_generation"))
            {
                None => None,
                Some(value) => match value.as_u64() {
                    Some(generation) => Some(generation),
                    None => {
                        note_refusal(
                            cp,
                            Some(&model_id),
                            RefusedCommand::Chat,
                            RefusalReason::WrongType,
                            None,
                        );
                        if let Err(err) = cp.publish(frame_for_chat_ack(
                            &model_id,
                            &nonce,
                            false,
                            Some("native_generation must be a non-negative integer"),
                        )) {
                            tracing::warn!(
                                model_id,
                                error = %err,
                                "a refused chat could not be acked"
                            );
                        }
                        return Ok(());
                    }
                },
            };
            // The reader returns to reading immediately; the write to
            // the resident's shim runs on its own thread — one of a
            // bounded number. See `deliver_chat`.
            let Some(slot) = cp.take_worker_slot() else {
                // Capacity refusal must ack so chat does not remain outstanding forever.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; chat was not delivered"
                );
                if let Err(err) = cp.publish(frame_for_chat_ack(
                    &model_id,
                    &nonce,
                    false,
                    Some(super::CHAT_BUSY),
                )) {
                    tracing::warn!(model_id, error = %err, "a refused chat could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                deliver_chat(&me, model_id, text, nonce, native_generation)
            });
        }
        CommandKind::Browse => {
            // Browse is Noise-authenticated, unsigned, read-only, and root-contained.
            let path = frame
                .body
                .as_ref()
                .and_then(|b| b.get("path"))
                .and_then(|p| p.as_str())
                .unwrap_or("")
                .to_string();
            // The correlation token, echoed on whichever listing answers this
            // browse. A directory read runs on a worker over a filesystem that
            // can be slow, so two browses sent close together are answered in
            // whatever order they finish; without the echo the caller cannot
            // tell which folder a reply is about. Absent for a device that
            // predates it, and then absent from the reply too rather than
            // invented.
            let nonce = frame
                .body
                .as_ref()
                .and_then(|b| b.get("nonce"))
                .and_then(|n| n.as_str())
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            // The reader returns to reading immediately; a filesystem read
            // on a slow disk must not block the link.
            let Some(slot) = cp.take_worker_slot() else {
                // Capacity refusal answers rather than leaving browse blank forever.
                tracing::warn!(
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a browse was not served"
                );
                if let Err(err) = cp.publish(frame_for_busy_listing(&path, nonce.as_deref())) {
                    tracing::warn!(error = %err, "a refused browse could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                serve_browse(&me, &path, nonce.as_deref());
            });
        }
        CommandKind::ResolvePaths => {
            let Some(request) = frame
                .body
                .as_ref()
                .and_then(|body| payload::ResolvePaths::from_body(body).ok())
            else {
                tracing::warn!(%device_id, "a resolve_paths request could not be understood; refused");
                refuse_request(cp, device_id, &frame.kind, refused_nonce(&frame));
                return Ok(());
            };
            let Some(slot) = cp.take_worker_slot() else {
                // Busy is direct too: nobody inspected the disk, and nothing
                // about this request belongs in the control-channel log.
                cp.queue(CpToTun::Direct {
                    device_id,
                    frame: frame_for_resolve_paths(payload::ResolvePathsAnswer::busy(
                        request.nonce,
                    )),
                });
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                let root = me
                    .session_file_root(&request.model_id)
                    .and_then(|access| crate::read::session_root(&access.root));
                let results = match root {
                    Ok(root) => {
                        crate::resolve_paths::resolve_candidates(&root, &request.candidates)
                            .into_iter()
                            .map(|(path, _)| path.map(|path| payload::ResolvedPath { path }))
                            .collect()
                    }
                    Err(err) => {
                        tracing::warn!(model_id = request.model_id, error = %err,
                            "path candidates named a session whose file root was refused");
                        vec![None; request.candidates.len()]
                    }
                };
                me.queue(CpToTun::Direct {
                    device_id,
                    frame: frame_for_resolve_paths(payload::ResolvePathsAnswer::results(
                        request.nonce,
                        results,
                    )),
                });
            });
        }
        CommandKind::FinishedChildren => {
            let Some(request) = frame
                .body
                .as_ref()
                .and_then(|body| payload::FinishedChildrenRequest::from_body(body).ok())
            else {
                tracing::warn!(%device_id, "a finished_children request could not be understood; refused");
                refuse_request(cp, device_id, &frame.kind, refused_nonce(&frame));
                return Ok(());
            };
            let nonce = request.nonce().to_string();
            match cp.finished_children_answer(request) {
                Ok(answer) => cp.queue(CpToTun::Direct {
                    device_id,
                    frame: frame_for_finished_children(answer),
                }),
                Err(err) => {
                    tracing::warn!(error = %err, "finished children could not be read; refused");
                    refuse_request(cp, device_id, &frame.kind, Some(nonce));
                }
            }
        }
        CommandKind::Read => {
            // A read is Noise-authenticated and unsigned, like `browse`, and
            // root-contained like it — but the root is one resident's own
            // working directory rather than the configured browsable tree.
            //
            // `device_id` is the one `tunneld` took from the session it
            // authenticated, and this arm is the reason that matters more here
            // than anywhere else: a read's answer carries the operator's file
            // contents, so a body that could name its own recipient would let
            // one enrolled phone have a file delivered to another's link.
            let body = frame.body.as_ref();
            let read_str = |field: &str| body.and_then(|b| b.get(field)).and_then(|v| v.as_str());
            // The session is echoed back so the phone can put the answer on the
            // screen that asked for it, and `read.rs` measured a window to fit
            // a frame with at most `MAX_STAMPED_BYTES` of it. Nothing bounds
            // this field where the nonce is bounded — the boundary forwards a
            // read body unexamined — so an id wider than that is not echoed at
            // all rather than widening a frame after it was measured. It can
            // name no session either way: the registry's own ids are far
            // shorter, so the answer is a refusal, and the nonce is what
            // correlates it.
            let model_id = read_str("model_id")
                .filter(|m| m.len() <= crate::read::MAX_STAMPED_BYTES)
                .unwrap_or("")
                .to_string();
            let path = read_str("path").unwrap_or("").to_string();
            // The correlation token, echoed on whichever answer this read gets,
            // for `browse`'s reason: a filesystem read runs on a worker and two
            // reads sent close together are answered in whatever order they
            // finish. Absent for a device that sends none, and then absent from
            // the answer rather than invented.
            let nonce = read_str("nonce")
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            // `offset` says where in a file to start, and nothing more: a read
            // that names one asks for a window there, and a read that names
            // none has not said which of the two questions it is asking. That
            // is left undecided here and resolved by `serve_read` against the
            // filesystem, because the operator types one path field for both
            // jobs and the phone cannot tell a file from a directory by the
            // text of a path. Absent and zero stay different — zero is the top
            // of a file, named — which is why the field is optional on the wire
            // rather than defaulted.
            let want = match body.and_then(|b| b.get("offset")) {
                None | Some(serde_json::Value::Null) => Want::Unresolved,
                Some(offset) => match offset.as_u64() {
                    Some(offset) => Want::Window(offset),
                    // The field is there, so a window was asked for, and there
                    // is no offset to give it one at. Answered as a window that
                    // could not be read rather than quietly demoted to a
                    // listing of something the device did not ask about — and
                    // answered here, since nothing about it needs a worker.
                    None => {
                        tracing::warn!(
                            model_id,
                            "a read named an offset that is not a byte count; nothing was read"
                        );
                        cp.queue(CpToTun::Direct {
                            device_id,
                            frame: frame_for_refused_read(
                                &model_id,
                                Want::Window(0),
                                &path,
                                nonce.as_deref(),
                                crate::read::UNREADABLE,
                                "that read could not be understood",
                            ),
                        });
                        return Ok(());
                    }
                },
            };
            // The reader returns to reading immediately; a filesystem read on a
            // slow disk must not block the link.
            let Some(slot) = cp.take_worker_slot() else {
                // Capacity refusal answers rather than leaving the screen that
                // asked blank forever: nothing on the phone times a read out.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a read was not served"
                );
                cp.queue(CpToTun::Direct {
                    device_id,
                    frame: frame_for_refused_read(
                        &model_id,
                        want,
                        &path,
                        nonce.as_deref(),
                        // Retryable, and it has to say so: `unreadable` reads
                        // as a fact about the file and would have the operator
                        // give up on one that reads perfectly well. `busy` is
                        // the word a resume and a forget already answer this
                        // same condition with.
                        "busy",
                        "the server is too busy to read a file right now",
                    ),
                });
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                serve_read(&me, device_id, model_id, path, want, nonce.as_deref());
            });
        }
        CommandKind::FoundTranscript => {
            // A page of a Claude Code conversation found running inside a
            // resident. Unsigned like `read`, and for its reason: it is a
            // read, of a file a session of the operator's own wrote, and
            // `device_id` is the one `tunneld` took from the session, so the
            // answer goes to the phone that asked and to no other.
            let body = frame.body.as_ref();
            let read_str = |field: &str| body.and_then(|b| b.get(field)).and_then(|v| v.as_str());
            // Bounded where a read's is, for its reason: the page is cut to a
            // budget measured with an id this wide, so a wider one is not
            // echoed. A found id is far shorter, so it names nothing anyway.
            let model_id = read_str("model_id")
                .filter(|m| m.len() <= crate::read::MAX_STAMPED_BYTES)
                .unwrap_or("")
                .to_string();
            // `tunneld` refuses a wider nonce before it gets here; one that
            // arrived some other way is not echoed onto a measured frame.
            let nonce = read_str("nonce")
                .filter(|n| !n.is_empty() && n.len() <= crate::read::MAX_STAMPED_BYTES)
                .map(str::to_string);
            let ask = super::found::FoundAsk::from_body(body);
            if ask == super::found::FoundAsk::Malformed {
                cp.queue(CpToTun::Direct {
                    device_id,
                    frame: super::found::found_transcript_frame(
                        super::found::refused_found_transcript(
                            &model_id,
                            nonce.as_deref(),
                            "unreadable",
                        ),
                    ),
                });
                return Ok(());
            }
            // The lookup lists the harness's projects directory, and the phone
            // asks again every few seconds while the conversation is open: on
            // a worker, never on the reader.
            let Some(slot) = cp.take_worker_slot() else {
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a found conversation was not read"
                );
                cp.queue(CpToTun::Direct {
                    device_id,
                    frame: super::found::found_transcript_frame(
                        super::found::refused_found_transcript(&model_id, nonce.as_deref(), "busy"),
                    ),
                });
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                me.serve_found_transcript(device_id, model_id, ask, nonce);
            });
        }
        CommandKind::UsageLimits => {
            // Signed because answering it starts harness processes; read here
            // for freshness and single use, independently of `tunneld`, like
            // every signed command. It names nothing, so nothing else is read.
            let Some(SignedAction::UsageLimits(_)) =
                signed_command(cp, &device_id, &frame, CommandKind::UsageLimits)
            else {
                return Ok(());
            };
            ask_usage(cp, device_id);
        }
        CommandKind::LaunchModels => {
            // Signed because answering the Codex row starts a harness; read
            // here for freshness and single use like every signed command, and
            // the row from inside the signature. Never answered on the reader:
            // see `launch_models::ask`.
            let Some(SignedAction::LaunchModels(asked)) =
                signed_command(cp, &device_id, &frame, CommandKind::LaunchModels)
            else {
                return Ok(());
            };
            let row = super::launch_models::row_for(asked.harness, asked.provider.as_deref());
            super::launch_models::ask(cp, device_id, row, asked.nonce);
        }
        CommandKind::Preview => {
            // Signed, unlike `read`, though both only look at a file. A read's
            // answer rides the Noise session that asked for it; a preview mints
            // a **URL**, and whoever holds that URL reads the file with no
            // session at all. So the path is read from the bytes the signature
            // covers, like every other command that creates authority.
            //
            // `device_id` is the one `tunneld` took from the session it
            // authenticated. It decides two things here — who is told the
            // token, and whose previous token is retired by this one — and
            // neither may come from the frame body: a device that could name
            // the recipient could choose who receives a capability.
            let Some(SignedAction::Preview(preview)) =
                signed_command(cp, &device_id, &frame, CommandKind::Preview)
            else {
                return Ok(());
            };
            let model_id = preview.model_id;
            let path = preview.path;
            let nonce = preview.nonce;
            // Nothing to hand the descriptor to. A server with no handoff
            // socket previews nothing, and this is the one place that can say
            // so — the check is here rather than on the worker so that a
            // misconfigured server does not spend a slot per tap.
            let Some(socket) = cp.preview_socket() else {
                tracing::warn!(
                    model_id,
                    "a device asked to preview a file on a server with no preview socket \
                     configured; nothing was minted"
                );
                refuse_request(cp, device_id, &frame.kind, refused_nonce(&frame));
                return Ok(());
            };
            // The reader returns to reading immediately; opening and verifying
            // a file runs on a worker, as a read does, so a slow disk cannot
            // delay the heartbeat or the kill path.
            let Some(slot) = cp.take_worker_slot() else {
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a preview was not minted"
                );
                refuse_request(cp, device_id, &frame.kind, refused_nonce(&frame));
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                mint_preview(&me, device_id, model_id, path, socket, nonce);
            });
        }
        CommandKind::Launch => {
            // A launch starts a process with write authority over a directory,
            // so the path and the flag are read from the signed bytes: a
            // `create` this server could not read used to become `false` and
            // the launch went ahead on it.
            let Some(SignedAction::Launch(launch)) =
                signed_command(cp, &device_id, &frame, CommandKind::Launch)
            else {
                return Ok(());
            };
            let path = launch.path;
            let create = launch.create;
            let name = launch.name;
            let coordinator = launch.coordinator;
            let nonce = launch.nonce;
            // Read from inside the signature, beside the path and the flag,
            // and never off the frame around it, which nothing signed. A
            // payload naming no harness is a Claude launch: a phone built
            // before the field existed signs one, and the harness it meant is
            // the only one that existed.
            let harness = launch.harness;
            // Both from inside the signature too: who serves the model decides
            // where the operator's words are sent.
            let provider = launch.provider;
            let harness_model = launch.harness_model;
            let Some(slot) = cp.take_worker_slot() else {
                // Capacity refusal states that launch was not attempted.
                tracing::warn!(
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a launch was not carried out"
                );
                let ack = frame_for_launch_ack(&nonce, Err(super::launch_refusal::BUSY));
                if let Err(err) = cp.publish(ack) {
                    tracing::warn!(error = %err, "a refused launch could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                launch_and_ack(
                    &me,
                    LaunchAsked {
                        requested: path,
                        create,
                        harness,
                        name,
                        coordinator,
                        provider,
                        harness_model,
                    },
                    nonce,
                );
            });
        }
        CommandKind::Resume => {
            // A resume starts a process on a session's own transcript, so its
            // target is read from the signed bytes. Absent, it used to become
            // an empty string and be answered about — a report on a session
            // nobody named, which reads as one about the session the operator
            // is looking at.
            let Some(SignedAction::Resume(resume)) =
                signed_command(cp, &device_id, &frame, CommandKind::Resume)
            else {
                return Ok(());
            };
            let model_id = resume.model_id;
            let prompt = resume.prompt;
            let nonce = resume.nonce;
            let Some(slot) = cp.take_worker_slot() else {
                // No state was read or action attempted, so the honest result is `busy`.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a resume was not carried out"
                );
                if let Err(err) = cp.publish(frame_for_resume_ack(&model_id, &nonce, "busy")) {
                    tracing::warn!(model_id, error = %err, "a refused resume could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                resume_and_ack(&me, model_id, prompt, nonce);
            });
        }
        CommandKind::Forget => {
            // A forget destroys a trace irreversibly, so its target is read
            // from the signed bytes and an absent one is refused rather than
            // defaulted.
            let Some(SignedAction::Forget(forget)) =
                signed_command(cp, &device_id, &frame, CommandKind::Forget)
            else {
                return Ok(());
            };
            let model_id = forget.model_id;
            let nonce = forget.nonce;
            let Some(slot) = cp.take_worker_slot() else {
                // Nothing was inspected or removed, so return retryable `busy`.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a forget was not carried out"
                );
                if let Err(err) = cp.publish(frame_for_forget_ack(&model_id, &nonce, "busy")) {
                    tracing::warn!(model_id, error = %err, "a refused forget could not be acked");
                }
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                forget_and_ack(&me, model_id, nonce);
            });
        }
        CommandKind::CancelNative => {
            let Some(SignedAction::CancelNative(cancel)) =
                signed_command(cp, &device_id, &frame, CommandKind::CancelNative)
            else {
                return Ok(());
            };
            let model_id = cancel.model_id;
            let generation = cancel.native_generation;
            let nonce = cancel.nonce;
            let Some(slot) = cp.take_worker_slot() else {
                cp.publish(frame_for_cancel_native_ack(
                    &model_id, generation, &nonce, "busy",
                ))?;
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                cancel_native_and_ack(&me, model_id, generation, nonce);
            });
        }
        CommandKind::ForgetMany => {
            let Some(SignedAction::ForgetMany(forget)) =
                signed_command(cp, &device_id, &frame, CommandKind::ForgetMany)
            else {
                return Ok(());
            };
            let original_len = forget.model_ids.len();
            let mut seen = HashSet::new();
            let model_ids = forget
                .model_ids
                .into_iter()
                .filter(|model_id| seen.insert(model_id.clone()))
                .collect::<Vec<_>>();
            let nonce = forget.nonce;
            // A list consisting solely of repetitions has no unambiguous
            // operator intent about which duplicate entry should be acted on.
            // It is acknowledged without deleting anything.
            if original_len > model_ids.len() && model_ids.len() == 1 {
                cp.publish(frame_for_forget_many_ack(
                    &nonce,
                    vec![payload::ForgetManyResult {
                        model_id: model_ids[0].clone(),
                        result: "duplicate-only".into(),
                    }],
                ))?;
                return Ok(());
            }
            let Some(slot) = cp.take_worker_slot() else {
                let results = model_ids
                    .into_iter()
                    .map(|model_id| payload::ForgetManyResult {
                        model_id,
                        result: "busy".into(),
                    })
                    .collect();
                cp.publish(frame_for_forget_many_ack(&nonce, results))?;
                return Ok(());
            };
            let me = cp.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                forget_many_and_ack(&me, model_ids, nonce);
            });
        }
        // Routed elsewhere by the table, so turned away above. Listed rather
        // than caught by a wildcard, so the next kind added to the table has
        // to be placed here or among the arms that carry one out.
        CommandKind::DictateBegin
        | CommandKind::DeployResponse
        | CommandKind::DeployEnroll
        | CommandKind::RevokeDevice
        | CommandKind::OpenApp
        | CommandKind::RootResponse
        | CommandKind::CloseApp
        | CommandKind::ListDevices
        | CommandKind::RenameDevice
        | CommandKind::Notify
        | CommandKind::DeployCommit => not_for_this_daemon(cp, device_id, &frame),
    }
    Ok(())
}

/// Refuses a command the table routes to another process: a deploy, an
/// enrolment, a root approval, a revoke, dictation, an app frame or one
/// `tunneld` answers itself. None of them may be carried out here, and one
/// arriving means the boundary forwarded what it should not have, so the
/// operator's log says so and the device is told by its nonce.
fn not_for_this_daemon(cp: &Cp, device_id: String, frame: &Frame) {
    tracing::warn!(
        kind = %frame.kind,
        %device_id,
        "a forwarded command is not for this daemon; refused"
    );
    refuse_request(cp, device_id, &frame.kind, refused_nonce(frame));
}

/// The nonce a refusal of `frame` is correlated by: `body.nonce`, or else the
/// `nonce` inside a signed `body.payload` — the same two places `tunneld`
/// reads to route an answer back to the connection that asked.
///
/// Kept only when it could have come from the app: non-empty, and no wider
/// than any nonce is held to, since the refusal echoes it. With none, nothing
/// is sent, and the phone's own deadline is what ends the request.
fn refused_nonce(frame: &Frame) -> Option<String> {
    let body = frame.body.as_ref()?;
    let nonce = match body.get("nonce").and_then(serde_json::Value::as_str) {
        Some(nonce) => nonce.to_string(),
        None => {
            let payload = body.get("payload").and_then(serde_json::Value::as_str)?;
            serde_json::from_str::<serde_json::Value>(payload)
                .ok()?
                .get("nonce")
                .and_then(serde_json::Value::as_str)?
                .to_string()
        }
    };
    (!nonce.is_empty() && nonce.len() <= payload::MAX_NONCE_BYTES).then_some(nonce)
}

/// Tells the device that sent `command` it was not carried out, by its nonce,
/// so the request it is waiting on ends now with the outcome its deadline
/// would have given. The reason is the caller's log line, never the wire's.
fn refuse_request(cp: &Cp, device_id: String, command: &str, nonce: Option<String>) {
    let Some(nonce) = nonce else {
        return;
    };
    cp.queue(CpToTun::Direct {
        device_id,
        frame: frame_for_request_refused(command, nonce),
    });
}

/// Joins identical model/mode stops before they consume workers. The first
/// caller runs the blocking stop; all joined nonces receive its outcome.
fn join_stop_in_flight(cp: &Cp, model_id: &str, mode: StopMode, nonce: &str) -> bool {
    let mut waiters = cp.stop_waiters.lock().expect("stop waiters");
    match waiters.get_mut(&(model_id.to_string(), mode)) {
        Some(nonces) => {
            nonces.push(nonce.to_string());
            true
        }
        None => {
            waiters.insert((model_id.to_string(), mode), Vec::new());
            false
        }
    }
}

/// Clears the in-flight mark and returns everything that joined it.
fn finish_stop_in_flight(cp: &Cp, model_id: &str, mode: StopMode) -> Vec<String> {
    cp.stop_waiters
        .lock()
        .expect("stop waiters")
        .remove(&(model_id.to_string(), mode))
        .unwrap_or_default()
}

/// Releases an in-flight mark for a stop that never ran.
fn abandon_stop_in_flight(cp: &Cp, model_id: &str, mode: StopMode) -> Vec<String> {
    finish_stop_in_flight(cp, model_id, mode)
}

fn stop_and_ack(cp: &Cp, model_id: String, mode: StopMode, nonce: String) {
    let result = match cp.stop_resident(&model_id, mode) {
        Ok(result) => result,
        Err(err) => {
            // Explicit failure preserves the stop acknowledgement contract.
            tracing::warn!(model_id, error = %err, "the stop could not be carried out");
            "failed"
        }
    };
    // Clear before publishing so later stops cannot join a completed one.
    let mut nonces = vec![nonce];
    nonces.extend(finish_stop_in_flight(cp, &model_id, mode));
    // Log individual ack persistence failure without suppressing other acks.
    for nonce in nonces {
        if let Err(err) = cp.publish(frame_for_ack(&model_id, &nonce, result)) {
            tracing::warn!(
                model_id,
                result,
                error = %err,
                "the stop was carried out but its ack could not be published"
            );
        }
    }
}

/// Runs resume off-reader and acknowledges its complete outcome vocabulary.
fn resume_and_ack(cp: &Cp, model_id: String, prompt: Option<String>, nonce: String) {
    let result = match cp.resume_resident(&model_id, prompt) {
        Ok(result) => result,
        Err(err) => {
            // Worker failure is an explicit failed resume.
            tracing::warn!(model_id, error = %err, "the resume could not be carried out");
            "failed"
        }
    };
    if let Err(err) = cp.publish(frame_for_resume_ack(&model_id, &nonce, result)) {
        tracing::warn!(
            model_id,
            result,
            error = %err,
            "the resume was carried out but its ack could not be published"
        );
    }
}

/// Runs forget off-reader. Only completed trace and record removal yields
/// `forgotten`; `not-found` means no record exists, while other outcomes leave
/// a record the caller can retry.
fn forget_and_ack(cp: &Cp, model_id: String, nonce: String) {
    let result = match cp.forget_resident(&model_id) {
        Ok(result) => result,
        Err(err) => {
            // Worker failure is explicit; the log retains partial-failure detail.
            tracing::warn!(model_id, error = %err, "the forget could not be carried out");
            "failed"
        }
    };
    if let Err(err) = cp.publish(frame_for_forget_ack(&model_id, &nonce, result)) {
        tracing::warn!(
            model_id,
            result,
            error = %err,
            "the forget was carried out but its ack could not be published"
        );
    }
}

fn cancel_native_and_ack(cp: &Cp, model_id: String, generation: u64, nonce: String) {
    let result = match cp.cancel_native(&model_id, generation, &nonce) {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(model_id, error = %error, "native cancellation could not be carried out");
            "failed"
        }
    };
    if let Err(error) = cp.ack_native_cancel_command(&model_id, generation, &nonce, result) {
        tracing::warn!(model_id, error = %error, "native cancellation ack could not be published");
    }
}

/// Retires exactly the signed ids, deepest first, and answers in the order
/// the device sent them. A parent named beside its children is reached after
/// them, so one request clears a stopped tree; a descendant left out of the
/// request, or refused by its own checks, is still there when the parent is
/// reached, and the parent then refuses `has-children` as it always has.
/// The order is a scheduling fact only: each independent row and nested
/// native parent runs through `forget_resident`; a wide set of terminal native
/// leaves is revalidated together under the same gates so its durable stores
/// can be replaced once. Nothing outside the signed list is touched.
fn forget_many_and_ack(cp: &Cp, model_ids: Vec<String>, nonce: String) {
    let order = match cp.removal_order(&model_ids) {
        Ok(order) => order,
        Err(error) => {
            // Request order is still safe: it can only leave a parent behind.
            tracing::warn!(
                error = %error,
                "bulk forget could not read ancestry; using request order"
            );
            (0..model_ids.len()).collect()
        }
    };
    let precompleted = match cp.prepare_native_retirement_batch(&model_ids) {
        Ok(ids) => ids,
        Err(error) => {
            // Each admitted record has its own durable retirement tombstone.
            // The ordinary loop below therefore completes it safely even when
            // a combined store replacement itself failed.
            tracing::warn!(error = %error, "bulk native retirement batching failed");
            Default::default()
        }
    };
    let mut outcomes: Vec<Option<&'static str>> = vec![None; model_ids.len()];
    for index in order {
        let model_id = &model_ids[index];
        let result = if precompleted.contains(model_id) {
            "forgotten"
        } else {
            match cp.forget_resident(model_id) {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(
                        model_id = model_id.as_str(),
                        error = %error,
                        "bulk forget item failed"
                    );
                    "failed"
                }
            }
        };
        outcomes[index] = Some(result);
    }
    let results = model_ids
        .into_iter()
        .zip(outcomes)
        .map(|(model_id, result)| payload::ForgetManyResult {
            model_id,
            result: result.unwrap_or("failed").to_string(),
        })
        .collect::<Vec<_>>();
    if let Err(error) = cp.publish(frame_for_forget_many_ack(&nonce, results)) {
        tracing::warn!(error = %error, "bulk forget ack could not be published");
    }
}

/// Runs the bounded shim write off-reader so chat cannot delay stop frames.
fn deliver_chat(
    cp: &Cp,
    model_id: String,
    text: String,
    nonce: String,
    native_generation: Option<u64>,
) {
    let send = match cp.is_native_resident(&model_id) {
        Ok(true) => native_generation
            .ok_or_else(|| anyhow::anyhow!("native chat requires native_generation"))
            .and_then(|generation| cp.send_to_native_resident(&model_id, &text, generation)),
        Ok(false) => cp.send_to_resident(&model_id, &text),
        Err(err) => Err(err),
    };
    let (delivered, reason) = match send {
        Ok(()) => (true, None),
        Err(e) => {
            tracing::warn!(model_id, error = %e, "chat could not be delivered");
            (false, Some(e.to_string()))
        }
    };
    // Record only successful delivery so the trace cannot contradict the ack.
    if delivered {
        if let Err(err) =
            cp.record_trace(&model_id, crate::adapter::user_message_trace_value(&text))
        {
            // Trace failure does not change the truthful delivery outcome.
            tracing::warn!(model_id, error = %err, "a delivered chat could not be recorded in the trace");
        }
    }
    // Report delivery explicitly; the nonce correlates a delayed or replayed ack.
    if let Err(e) = cp.publish(frame_for_chat_ack(
        &model_id,
        &nonce,
        delivered,
        reason.as_deref(),
    )) {
        tracing::warn!(model_id, error = %e, "could not publish a chat ack");
    }
}

/// Hands a compact to the resident's shim, and acks only what actually failed.
///
/// A successful hand-off acks *nothing* here. The instruction has been
/// delivered, not carried out: the outcome comes back from the shim as
/// `CompactOutcome` and is acked there, or the deadline sweep acks
/// `Unanswered`. Acking success at this point would tell the operator a
/// compaction happened when all that happened was a write to a pipe.
fn deliver_compact(cp: &Cp, model_id: String, nonce: String) {
    match cp.is_native_resident(&model_id) {
        Ok(true) => {
            let result = cp.send_native_control_command(
                &model_id,
                crate::adapter::NativeCommand::Compact {
                    nonce: nonce.clone(),
                },
            );
            if let Err(err) = result {
                let unsupported = err.to_string().starts_with("unsupported:");
                if let Err(err) = cp.publish(frame_for_compact_ack(
                    &model_id,
                    &nonce,
                    if unsupported {
                        payload::CompactResult::Unsupported
                    } else {
                        payload::CompactResult::Failed
                    },
                    Some(if unsupported {
                        "This harness can’t compact here yet."
                    } else {
                        "Couldn’t reach this conversation. Try again."
                    }),
                )) {
                    tracing::warn!(model_id, error = %err, "a native compact refusal could not be acked");
                }
            }
            return;
        }
        Err(err) => {
            tracing::warn!(model_id, error = %err, "native compact target could not be checked");
            if let Err(err) = cp.publish(frame_for_compact_ack(
                &model_id,
                &nonce,
                payload::CompactResult::Failed,
                Some("Couldn’t check this conversation. Try again."),
            )) {
                tracing::warn!(model_id, error = %err, "an unverifiable compact could not be acked");
            }
            return;
        }
        Ok(false) => {}
    }
    if let Err(err) = cp.send_compact_to_resident(&model_id, &nonce) {
        tracing::warn!(model_id, error = %err, "a compact could not be delivered");
        if let Err(err) = cp.publish(frame_for_compact_ack(
            &model_id,
            &nonce,
            payload::CompactResult::Failed,
            Some(&err.to_string()),
        )) {
            tracing::warn!(model_id, error = %err, "an undelivered compact could not be acked");
        }
    }
}

/// The sentence for a model this resident does not offer.
///
/// Kept apart from the one below because the two are answered differently: this
/// one is a name the session knows nothing about, and another name from the
/// same sheet works.
const NOT_ON_THE_LIST: &str = "That model is not one this session offers.";

/// The sentence for a resident that has not said which models it offers.
///
/// The other half of the distinction, and the half that has an answer: a shim
/// older than this instruction reports no list and never will, so the session
/// has to be stopped and started. Explaining either of these two with the other
/// sends the operator somewhere useless.
///
/// **"Yet", and "if", are both load-bearing.** An older shim is the common
/// cause and the only one worth naming, but it is not the only one: a Codex
/// resident learns its model and its list from two replies with no ordering
/// between them, so for the moment between them it has reported a model and no
/// list — and a resident whose harness answered with an empty list reaches this
/// same sentence. An unhedged "sessions started before the last update never
/// will" states a cause this side cannot know, and states it to an operator
/// whose session may be about to answer on its own. The hedge keeps the
/// sentence true in every case that reaches it while still naming the one
/// remedy that ever helps.
const NO_LIST_REPORTED: &str = "This session has not said which models it offers yet. \
If it was started before the last update it never will — stop and start it to change the model.";

/// Hands a model switch to the resident's shim, and acks only what this side
/// decided or what actually failed.
///
/// A successful hand-off acks *nothing* here, exactly as a compact's does. The
/// instruction has been delivered, not taken: the outcome comes back from the
/// shim as `HarnessModelOutcome` and is acked there, or the deadline sweep acks
/// `Unanswered`. Acking success at this point would tell the operator their
/// session had changed model when all that happened was a write to a pipe.
///
/// **This is the only producer of `Refused`**, and it travels in the ack rather
/// than as a `refused` record in the trace. The phone is holding a nonce and
/// waiting on it; a record that names none leaves that sheet waiting for an
/// answer that never comes.
///
/// The list is checked before any harness is asked, and a resident that
/// reported no list refuses everything — the shape an empty `pinned_signers`
/// already has. Guessing a list for a resident that offered none would send a
/// string to a harness nothing has checked.
fn deliver_harness_model(cp: &Cp, model_id: String, harness_model: String, nonce: String) {
    match cp.is_native_resident(&model_id) {
        Ok(true) => {
            let result = cp.send_native_control_command(
                &model_id,
                crate::adapter::NativeCommand::SelectModel {
                    harness_model,
                    nonce: nonce.clone(),
                },
            );
            if let Err(err) = result {
                let unsupported = err.to_string().starts_with("unsupported:");
                if let Err(err) = cp.publish(frame_for_harness_model_ack(
                    &model_id,
                    &nonce,
                    if unsupported {
                        payload::HarnessModelResult::Unsupported
                    } else {
                        payload::HarnessModelResult::Failed
                    },
                    Some(if unsupported {
                        "This harness can’t switch models here yet."
                    } else {
                        "Couldn’t reach this conversation. Try again."
                    }),
                )) {
                    tracing::warn!(model_id, error = %err, "a native model-switch refusal could not be acked");
                }
            }
            return;
        }
        Err(err) => {
            tracing::warn!(model_id, error = %err, "native model target could not be checked");
            if let Err(err) = cp.publish(frame_for_harness_model_ack(
                &model_id,
                &nonce,
                payload::HarnessModelResult::Failed,
                Some("Couldn’t check this conversation. Try again."),
            )) {
                tracing::warn!(model_id, error = %err, "an unverifiable model switch could not be acked");
            }
            return;
        }
        Ok(false) => {}
    }
    let refusal = match cp.offered_harness_models(&model_id) {
        None => Some(NO_LIST_REPORTED),
        Some(offered) if !offered.iter().any(|m| m == &harness_model) => Some(NOT_ON_THE_LIST),
        Some(_) => None,
    };
    if let Some(detail) = refusal {
        if let Err(err) = cp.publish(frame_for_harness_model_ack(
            &model_id,
            &nonce,
            payload::HarnessModelResult::Refused,
            Some(detail),
        )) {
            tracing::warn!(model_id, error = %err, "a refused model switch could not be acked");
        }
        return;
    }
    if let Err(err) = cp.send_harness_model_to_resident(&model_id, &harness_model, &nonce) {
        tracing::warn!(model_id, error = %err, "a model switch could not be delivered");
        if let Err(err) = cp.publish(frame_for_harness_model_ack(
            &model_id,
            &nonce,
            payload::HarnessModelResult::Failed,
            Some(&err.to_string()),
        )) {
            tracing::warn!(model_id, error = %err, "an undelivered model switch could not be acked");
        }
    }
}

/// What a signed launch asked for, read out of the signed bytes.
struct LaunchAsked {
    requested: String,
    create: bool,
    harness: proto::harness::Harness,
    name: Option<String>,
    coordinator: bool,
    provider: Option<String>,
    harness_model: Option<String>,
}

fn launch_and_ack(cp: &Cp, asked: LaunchAsked, nonce: String) {
    let requested = asked.requested;
    let mut used = None;
    let ack = match cp.launch_from_wire_named_as(
        &requested,
        asked.create,
        asked.harness,
        asked.name.as_deref(),
        asked.coordinator,
        super::LaunchModel {
            provider: asked.provider.as_deref(),
            harness_model: asked.harness_model.as_deref(),
        },
    ) {
        Ok(launched) => {
            if let Some(model) = launched.harness_model {
                used = Some((launched.row, model));
            }
            let model_id = launched.model_id;
            frame_for_launch_ack(&nonce, Ok(&model_id))
        }
        Err(err) => {
            // The whole chain: the phone is sent only the outermost clause,
            // and the cause beneath it is what the operator reads here.
            tracing::warn!(
                path = %requested,
                error = format!("{err:#}"),
                "a launch asked for by a device was refused"
            );
            frame_for_launch_ack(&nonce, Err(&err.to_string()))
        }
    };
    if let Err(err) = cp.publish(ack) {
        tracing::warn!(error = %err, "a launch ack could not be published");
    }
    // After the ack, so the file write never delays the launch's answer.
    if let Some((row, model)) = used {
        cp.launch_models().record(row, &model);
    }
}

/// Answers browse failures in-band rather than leaving the caller silent.
///
/// Both answers — the listing and the refusal — carry the browse's own token
/// back, because the refusal is the one a caller is likeliest to attribute to
/// the wrong folder.
fn serve_browse(cp: &Cp, requested: &str, nonce: Option<&str>) {
    let listing = match cp.list_dir(requested) {
        Ok(l) => payload::Listing {
            path: on_the_wire(&l.path),
            parent: l.parent.as_deref().map(on_the_wire),
            root: Some(on_the_wire(&l.root)),
            here_sessions: Some(l.here_sessions as u64),
            entries: l
                .entries
                .iter()
                .map(|e| payload::Entry {
                    name: e.name.clone(),
                    sessions: e.sessions as u64,
                    modified: e.modified,
                })
                .collect(),
            error: None,
            // The token the browse carried, or none at all for a device that
            // sent none: inventing one would give the caller something to
            // correlate against that correlates with nothing it asked for.
            nonce: nonce.map(str::to_string),
        },
        Err(err) => refused_listing(requested, &err.to_string(), nonce),
    };
    if let Err(err) = cp.publish(frame("control", None, payload::LISTING, listing.to_body())) {
        tracing::warn!(error = %err, "a directory listing could not be published");
    }
}

/// What a `read` asked for.
///
/// Two answers — the names inside a directory, or a window of one file's text
/// — and three ways of asking. A read naming an offset asks for a window
/// there. A read naming none has asked about a path without saying what kind of
/// thing it is, which is the honest state of a path somebody typed, and
/// [`resolve_want`] settles it against the filesystem before anything is read.
///
/// [`Want::Unresolved`] is not a third answer. It reaches
/// [`frame_for_refused_read`] only where a refusal happens before the
/// filesystem could be consulted at all — a session that does not resolve, a
/// server with no worker free — and is refused there in the shape a read with
/// no offset has always been refused in: a listing carrying a sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Unresolved,
    Listing,
    Window(u64),
}

/// Which of the two questions a read that named no offset was asking.
///
/// The single point where the presence of `offset` stops deciding and the
/// filesystem starts. The operator's approved design gives the explorer one
/// path field for both jobs — a path naming a file opens the reader, a path
/// naming a directory lists it — and the server is the only party that knows
/// which it is: the phone has a string, and an extension or a trailing slash is
/// a guess about a filesystem it cannot see. Deciding it on the phone instead
/// costs a listing that comes back carrying an error and a second read to
/// correct it, which is an error state on screen for the most ordinary thing
/// anybody does with a path field.
///
/// A path that is not a regular file — absent, a directory, outside the root —
/// resolves to a listing, and `read.rs` then refuses it with the vocabulary it
/// already has. Nothing is decided here that changes what a refusal says.
fn resolve_want(root: &std::path::Path, requested: &str, want: Want) -> Want {
    match want {
        Want::Unresolved if crate::read::names_a_regular_file(root, requested) => Want::Window(0),
        Want::Unresolved => Want::Listing,
        settled => settled,
    }
}

fn frame_for_resolve_paths(answer: payload::ResolvePathsAnswer) -> Frame {
    frame(
        "control",
        None,
        payload::RESOLVE_PATHS_ANSWER,
        answer.to_body(),
    )
}

fn frame_for_request_refused(command: &str, nonce: String) -> Frame {
    frame(
        "control",
        None,
        payload::REQUEST_REFUSED,
        payload::RequestRefused {
            command: command.to_string(),
            nonce,
        }
        .to_body(),
    )
}

fn frame_for_finished_children(answer: payload::FinishedChildrenAnswer) -> Frame {
    frame(
        "control",
        None,
        payload::FINISHED_CHILDREN_ANSWER,
        answer.to_body(),
    )
}

/// Answers a read from inside one resident's own working directory.
///
/// Never `publish`. `Outbox::publish` appends every frame to the
/// control-channel log — which nothing prunes, and which is read whole into
/// memory the first time each channel's sequence is derived after a restart —
/// and then hands it to the hub as a `Deliver`, which is broadcast to every
/// device subscribed to `control`. Answering a read that way would write the
/// operator's file contents into that log permanently and put one phone's
/// reading on every other phone's link. `Direct` is the route that exists for
/// exactly this: one device, no store.
///
/// Both answers — the contents and every refusal — go back the same way, for
/// the reason `serve_browse` sends its refusals: a read the device hears
/// nothing about is a screen that waits forever, and nothing on the phone
/// times one out.
fn serve_read(
    cp: &Cp,
    device_id: String,
    model_id: String,
    requested: String,
    want: Want,
    nonce: Option<&str>,
) {
    // The registry transaction is over before any of the filesystem work
    // below begins: `session_dir` hands back a path and holds nothing. A slow
    // read under that lock would block every other `with` caller, the stop
    // path among them — and the stop path writes its intent to the registry
    // *before* the kill, so what waits there is the kill switch.
    let root = cp.session_file_root(&model_id).and_then(|access| {
        crate::read::session_root(&access.root).map(|root| (root, access.native))
    });
    // Both what was answered and the shape a refusal takes, because a read
    // whose kind the filesystem settled must be refused in the shape it was
    // settled to: a window too large for the link is a window that could not be
    // sent, not a directory that could not be listed.
    let (want, answer) = match root {
        Ok((root, native)) => {
            let want = resolve_want(&root, &requested, want);
            let answer = match want {
                // A read that named no offset and resolved to neither: settled
                // above, so this arm is what a third answer would have to
                // invent, and there is none to invent.
                Want::Unresolved | Want::Listing => frame_for_file_listing(
                    &model_id,
                    crate::read::listing(&root, &requested),
                    nonce,
                    native.clone(),
                ),
                Want::Window(offset) => frame_for_file_window(
                    &model_id,
                    crate::read::window(&root, &requested, offset),
                    nonce,
                    native.clone(),
                ),
            };
            (want, answer)
        }
        Err(err) => {
            // Which of the two it was — no such session, or a working
            // directory that has gone — goes to the operator's log. The device
            // is told it could not be read, exactly as `read.rs` decides for a
            // path: "you may not look here" and "there is nothing here" are
            // different readings of a filesystem and a device gets neither.
            tracing::warn!(
                model_id,
                error = %err,
                "a device asked to read inside a session whose directory could not be resolved"
            );
            let native = cp.native_file_metadata(&model_id).ok().flatten();
            let refusal_sentence = if native.is_some() {
                "native file access is unsupported or its execution-owner authority is unverified"
            } else {
                "that session's directory could not be read"
            };
            let mut refusal = frame_for_refused_read(
                &model_id,
                want,
                &requested,
                nonce,
                crate::read::UNREADABLE,
                refusal_sentence,
            );
            apply_native_file_metadata(&mut refusal, native);
            (want, refusal)
        }
    };
    cp.queue(CpToTun::Direct {
        device_id,
        frame: fits_the_link(answer, &model_id, want, nonce),
    });
}

/// Opens what a device asked to preview, hands the descriptor to `tunneld`,
/// and announces the token that redeems it.
///
/// **In that order, and the order is the point — but the order narrows the
/// race rather than closing it.** `hand_over` returns when `sendmsg` succeeds,
/// which means the descriptor is in the receiving socket's buffer, *not* that
/// `tunneld` has taken it off and put the token in its store; and the
/// announcement travels a different socket with no ordering relation to that
/// one. So a phone holding a URL the tunnel cannot yet redeem is possible in
/// principle. It needs a TLS round trip, a render and a GET to beat a local
/// task hop, so it is vanishingly unlikely — but it is not impossible, and
/// nothing here would report it if it happened.
///
/// What it would look like is worth knowing, because nothing recovers from it:
/// the GET is answered with a bare 404 inside a `sandbox=""` frame, which the
/// app cannot see across, and nothing re-fetches. The reverse order would make
/// exactly that the ordinary outcome of a first request — a blank page with no
/// way to tell it from an empty file — which is why this order is still the
/// one to keep.
///
/// **A refusal is answered by the operator's log and nothing else, today.**
/// There is no `preview_refused` on the wire — the app parses `preview_ready`
/// and nothing else for this — so a file that cannot be previewed leaves the
/// asking screen with no answer at all. That makes a deadline on that screen
/// load-bearing, exactly as it is for a read, whose answer can also go missing
/// in silence. A refusal shape of its own is real work, not done here.
fn mint_preview(
    cp: &Cp,
    device_id: String,
    model_id: String,
    requested: String,
    socket: std::path::PathBuf,
    nonce: Option<String>,
) {
    // The registry transaction is over before any filesystem work begins, for
    // `serve_read`'s reason: a slow open under that lock would block every
    // other `with` caller, the stop path among them.
    let (root, native) = match cp.session_file_root(&model_id).and_then(|access| {
        crate::read::session_root(&access.root).map(|root| (root, access.native))
    }) {
        Ok(access) => access,
        Err(err) => {
            // Which of the two it was — no such session, or a working
            // directory that has gone — goes to the operator's log, as it does
            // for a read.
            tracing::warn!(
                model_id,
                error = %err,
                "a device asked to preview a file in a session whose directory could not be \
                 resolved"
            );
            return;
        }
    };
    let verified = match crate::preview::open_preview(&root, &requested) {
        Ok(verified) => verified,
        Err(refusal) => {
            tracing::warn!(
                model_id,
                requested,
                ?refusal,
                "a file a device asked to preview will not be served as one"
            );
            return;
        }
    };
    let kind = verified.kind().as_str().to_string();
    let token = mint_preview_token();
    if let Err(err) = crate::preview::hand_over(&socket, &device_id, &token, verified) {
        tracing::warn!(
            model_id,
            error = %err,
            "a verified preview could not be handed to the tunnel; no token was announced"
        );
        return;
    }
    cp.queue(CpToTun::PreviewMinted {
        device_id,
        model_id,
        token,
        kind,
        nonce,
        native,
    });
}

/// Opens an app for one signed `open_app`, on a worker, and answers the
/// connection that asked: `app_ready` or `app_refused`, never for an open a
/// newer one superseded, which the phone has already moved past.
fn open_app(
    cp: &Cp,
    generation: u64,
    device_id: String,
    conn: u64,
    open: proto::action::OpenApp,
    tunel_origin: String,
) {
    let proto::action::OpenApp {
        model_id,
        path,
        screen,
        nonce,
        ..
    } = open;
    // The registry transaction is over before any filesystem work begins, for
    // `serve_read`'s reason.
    let root = match cp
        .session_file_root(&model_id)
        .and_then(|access| crate::read::session_root(&access.root))
    {
        Ok(root) => root,
        Err(err) => {
            tracing::warn!(
                model_id,
                error = %err,
                "a device asked to open an app in a session whose directory could not be resolved"
            );
            cp.queue(CpToTun::AppRefused {
                device_id,
                conn,
                nonce,
                model_id,
                path,
                reason: proto::app::AppRefusal::NotAnApp,
                detail: None,
            });
            return;
        }
    };
    let request = crate::app::supervisor::OpenRequest {
        device_id: device_id.clone(),
        conn,
        root,
        requested: path.clone(),
        tunel_origin,
        screen,
    };
    match cp.apps.open(generation, request) {
        Ok(opened) => cp.queue(CpToTun::AppReady {
            device_id,
            conn,
            nonce,
            model_id,
            path,
            name: opened.name,
            port: opened.port,
            started: opened.started,
        }),
        Err((proto::app::AppRefusal::Superseded, _)) => {
            tracing::debug!(
                model_id,
                path,
                "an app open was superseded; nothing is answered"
            );
        }
        Err((reason, detail)) => cp.queue(CpToTun::AppRefused {
            device_id,
            conn,
            nonce,
            model_id,
            path,
            reason,
            detail,
        }),
    }
}

/// A preview token: 32 bytes from the OS random source, hex.
///
/// **From `OsRng`, not the thread RNG.** This is a bearer credential — nothing
/// identifies a device on the plain GET that redeems it, so guessing one is
/// reading a file — and the ordinary generator is seeded once per thread and
/// is not built to be unguessable from its own output. Thirty-two bytes so
/// that the window a token lives in is what bounds it, and not the number of
/// guesses that fit in the window.
fn mint_preview_token() -> String {
    let mut raw = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    hex::encode(raw)
}

/// One directory's names, stamped with the session it is about and the token
/// the read carried. `read.rs` leaves both blank: it is not the thing that
/// knows which session asked or what it correlated against.
fn frame_for_file_listing(
    model_id: &str,
    mut listing: payload::FileListing,
    nonce: Option<&str>,
    native: Option<payload::NativeFileMetadata>,
) -> Frame {
    listing.model_id = model_id.to_string();
    listing.native = native;
    listing.nonce = nonce.map(str::to_string);
    read_frame(model_id, payload::FILE_LISTING, listing.to_body())
}

/// One window of one file, stamped the same way.
fn frame_for_file_window(
    model_id: &str,
    mut window: payload::FileWindow,
    nonce: Option<&str>,
    native: Option<payload::NativeFileMetadata>,
) -> Frame {
    window.model_id = model_id.to_string();
    window.native = native;
    window.nonce = nonce.map(str::to_string);
    read_frame(model_id, payload::FILE_WINDOW, window.to_body())
}

/// A read the *server* declined, in whichever shape was asked for.
///
/// Two vocabularies, because the two payloads carry a refusal differently and
/// each is read by something different: a listing's `error` is a sentence the
/// phone shows as it stands, and a window's `refused` is a machine word the
/// phone writes its own sentence from. Sending prose where a word belongs
/// would put a fragment of this server's English into a reader's refusal line.
fn frame_for_refused_read(
    model_id: &str,
    want: Want,
    requested: &str,
    nonce: Option<&str>,
    word: &str,
    sentence: &str,
) -> Frame {
    match want {
        // A read with no offset that was refused before the filesystem could
        // settle it is refused as a listing: that is the shape such a read has
        // always been answered in, and the phone reads a listing's `error` as a
        // sentence it can show whatever it went on to ask for.
        Want::Unresolved | Want::Listing => frame_for_file_listing(
            model_id,
            payload::FileListing {
                model_id: String::new(),
                native: None,
                // The request as asked for, since nothing resolved it.
                path: requested.to_string(),
                entries: Vec::new(),
                truncated: None,
                error: Some(sentence.to_string()),
                nonce: None,
            },
            nonce,
            None,
        ),
        Want::Window(offset) => frame_for_file_window(
            model_id,
            payload::FileWindow {
                model_id: String::new(),
                native: None,
                path: requested.to_string(),
                // Nothing was measured, so nothing is claimed about the file's
                // size. A refusal that invented one would size the rail against
                // a number nobody read.
                total: 0,
                offset,
                length: 0,
                first_line: None,
                text: String::new(),
                refused: Some(word.to_string()),
                nonce: None,
            },
            nonce,
            None,
        ),
    }
}

fn apply_native_file_metadata(frame: &mut Frame, native: Option<payload::NativeFileMetadata>) {
    let Some(native) = native else { return };
    let Some(body) = frame.body.as_mut() else {
        return;
    };
    if let Some(object) = body.as_object_mut() {
        object.insert(
            "native".into(),
            serde_json::to_value(native).expect("native metadata serializes"),
        );
    }
}

/// The envelope every read answer travels in.
///
/// `control`, because that is the channel a device's own answers come back on,
/// and **`seq: 0`**, which `frame` stamps: this arrives at the phone as a live
/// frame, where gap detection compares control sequences, and any placeholder
/// larger than what the channel actually holds would have the app announce a
/// gap and then walk a backlog of thousands of heartbeats to fill it. A
/// sequence would be meaningless here anyway — nothing stored this frame, so
/// there is no position for it to have.
fn read_frame(model_id: &str, kind: &str, body: serde_json::Value) -> Frame {
    frame(
        "control",
        (!model_id.is_empty()).then_some(model_id),
        kind,
        body,
    )
}

/// The answer, or a refusal in its place when it is too large to be delivered
/// at all.
///
/// A window's text is already cut to fit — `read.rs` measures the serialized
/// frame against placeholders wider than anything stamped here — but the
/// *path* a device sends is bounded nowhere, and a refusal echoes it back so
/// the caller can see what was refused. On the published path an oversized
/// record is replaced by the store's own marker; the direct path has no such
/// step, so a frame past the ceiling is one the phone simply never hears
/// about. Measured and replaced here, with the path left out and the token
/// kept: the nonce is what correlates an answer, and a path that cannot be
/// delivered cannot be shown either.
fn fits_the_link(answer: Frame, model_id: &str, want: Want, nonce: Option<&str>) -> Frame {
    let size = serde_json::to_string(&answer)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if size <= crate::store::MAX_DELIVER_BYTES {
        return answer;
    }
    tracing::warn!(
        model_id,
        bytes = size,
        "a read's answer is too large for the link; refusing it rather than sending nothing"
    );
    frame_for_refused_read(
        model_id,
        want,
        "",
        nonce,
        "too_large",
        "that read is too large to answer",
    )
}

/// A resolved path as the JSON wire carries it.
///
/// `list_dir` refuses a listing whose own path, parent or root is not valid
/// UTF-8 before returning — a UTF-8 symlink name can still resolve to a
/// non-UTF-8 target, and a name that cannot be sent and echoed back unchanged
/// would invite the device to ask for a directory that does not exist. So every
/// path that reaches here has already been checked, and this states which check
/// it is relying on rather than quietly substituting a lossy spelling.
fn on_the_wire(path: &std::path::Path) -> String {
    path.to_str()
        .expect("list_dir refuses a listing whose paths are not valid UTF-8")
        .to_string()
}

/// How many whole records a page of frames carries.
///
/// Not `frames.len()`: a record too large for one frame leaves the store as
/// several frames sharing its sequence, so counting frames answers a different
/// question — and the tail is measured in records, because that is the unit the
/// phone asked for and the unit a page boundary must never split.
///
/// The frames are sequence-ascending, so equal sequences are adjacent.
fn records_in(frames: &[Frame]) -> usize {
    let mut count = 0;
    let mut last = None;
    for f in frames {
        if last != Some(f.seq) {
            count += 1;
            last = Some(f.seq);
        }
    }
    count
}

/// Reads a signed command out of the frame that carried it, or records a
/// refusal and answers `None`. Every arm of [`inbound`] that carries out a
/// signed command calls it, and so does [`dispatch`]'s app open; dictation
/// reads its own through the two halves, [`parse_signed_command`] and
/// [`validate_signed_command`].
///
/// **This is the second of two enforcers, and neither is optional.** `tunneld`
/// parses the same payload with the same type at the trust boundary; the link
/// that brings the frame here is a loopback socket with no authentication of
/// its own, so a control plane that trusted what arrived on it would be one
/// misconfigured listener away from having no strict parse at all.
///
/// `kind` says which arm this is, and the table says what a refusal of it is
/// recorded as, so the two cannot drift apart: the parse compares the
/// payload's own action against the word the table gives `kind`, and a
/// mismatched pairing would refuse every valid frame of that kind loudly
/// rather than file a refusal under the wrong word.
fn signed_command(
    cp: &Cp,
    device_id: &str,
    frame: &Frame,
    kind: CommandKind,
) -> Option<SignedAction> {
    let Some(command) = kind.spec().refused_as else {
        // Only a session kind has no refusal word, and no arm reads one of
        // those as a signed command. Not carried out either way.
        tracing::warn!(
            kind = kind.as_wire(),
            "a command with no refusal word was read as a signed one; not carried out"
        );
        return None;
    };
    let refuse = |because: RefusalReason, nonce: Option<&str>| {
        tracing::warn!(
            command = command.as_wire(),
            because = because.as_wire(),
            "a signed command could not be read as one and was not carried out"
        );
        note_refusal(cp, frame.model_id.as_deref(), command, because, nonce);
        None
    };
    let action = match parse_signed_command(frame, kind) {
        Ok(action) => action,
        Err(because) => {
            // A payload re-kinded under another frame kind still read as a
            // command, and its nonce is what the asking device matches on. A
            // payload that did not read has none to give.
            let read = frame
                .body
                .as_ref()
                .and_then(|body| SignedAction::from_signed_body(body).ok());
            return refuse(because, read.as_ref().map(SignedAction::nonce));
        }
    };
    if let Err(because) = validate_signed_command(cp, device_id, kind, &action) {
        return refuse(because, Some(action.nonce()));
    }
    Some(action)
}

/// Shared second-enforcer parse, also used by the non-durable dictation path:
/// the frame's kind must be `kind`, and the payload's own action the one the
/// table gives `kind` ([`CommandKind::accepts`]).
pub(crate) fn parse_signed_command(
    frame: &Frame,
    kind: CommandKind,
) -> Result<SignedAction, RefusalReason> {
    if CommandKind::from_wire(&frame.kind) != Some(kind) {
        return Err(RefusalReason::UnknownAction);
    }
    read_command(
        frame.body.as_ref().unwrap_or(&serde_json::Value::Null),
        kind,
    )
}

/// Freshness and durable per-device nonce spending, independent of how the
/// caller answers a refusal. This never publishes a refusal record itself.
///
/// The rule is [`proto::freshness::admit`]'s, the same one `tunneld` applies
/// against its own log, with `kind`'s own nonce rule from the table: an empty
/// nonce where the table requires one is refused, freshness is judged before
/// the spend so a stale command does not burn the nonce the device will send
/// again, and only `preview` may carry no nonce, which spends nothing and so is
/// not single-use.
pub(crate) fn validate_signed_command(
    cp: &Cp,
    device_id: &str,
    kind: CommandKind,
    action: &SignedAction,
) -> Result<(), RefusalReason> {
    let Auth::Signed { nonce: rule, .. } = kind.spec().auth else {
        // A session kind has no signed payload to admit.
        return Err(RefusalReason::UnknownAction);
    };
    // A signature says who wrote a command and that nothing changed it, and
    // says nothing about when. Without the freshness check a payload captured
    // once is a command that keeps working for as long as the key stays
    // enrolled; without the spend it works more than once inside the window.
    match proto::freshness::admit(rule, device_id, action, &cp.nonces, proto::frame::now_ms()) {
        Err(RefusalReason::Stale) => {
            if action.issued_at() == proto::freshness::UNSTAMPED {
                // Refused under the same word as a command signed too long ago,
                // because the phone can do nothing different with a second one. The
                // operator's server log is the only place the real cause — a device
                // running an app older than this server — is visible. Keep the
                // message fixed so this validator can also serve ephemeral input.
                tracing::warn!(
                    "a signed command carried no issued_at and was refused as stale; the device is running an app that predates the field"
                );
            }
            Err(RefusalReason::Stale)
        }
        Err(because) => Err(because),
        // Not a refusal: the command stays single-use for as long as this
        // daemon runs, and refusing the operator's stop because a file
        // could not be written would be the worse failure. What was lost is
        // the half that survives a restart, so that is what is said.
        Ok(proto::freshness::Admitted::Spent(proto::freshness::Persistence::InMemoryOnly(why))) => {
            tracing::warn!(
                device = %device_id,
                error = %why,
                "the nonce log could not be written; a replay is refused only until this daemon restarts"
            );
            Ok(())
        }
        Ok(
            proto::freshness::Admitted::Spent(proto::freshness::Persistence::Durable)
            | proto::freshness::Admitted::NothingSpent,
        ) => Ok(()),
    }
}

/// Queues a device for the usage limits, and starts the check if none is
/// running.
///
/// **The check never runs on the reader, and never on a worker slot.** It
/// starts two harnesses and can wait out [`crate::usage::DEADLINE_MS`] on
/// them, and a slot held that long is one a stop cannot have. So there is at
/// most one usage thread, whatever arrives: a device that asks while it runs
/// is added to the waiters and answered when it lands, and a second ask from
/// the same device is answered once. No thread, slot or process is spent per
/// request — which is what keeps a phone opening Settings repeatedly from
/// piling anything up.
fn ask_usage(cp: &Arc<Cp>, device_id: String) {
    let start = {
        let mut waiters = cp.usage_waiters.lock().unwrap_or_else(|e| e.into_inner());
        if !waiters.asks.contains(&device_id) {
            waiters.asks.push(device_id);
        }
        !std::mem::replace(&mut waiters.running, true)
    };
    if start {
        let me = cp.clone();
        std::thread::spawn(move || answer_usage(&me));
    }
}

/// Runs the usage check and answers everyone waiting, until nobody is.
///
/// A device that asked while a check was running is answered with that
/// check's reading, which is at most the deadline old. The loop then asks
/// [`crate::usage::check_all`] again for anyone who arrived meanwhile, which
/// the cache answers without starting anything. Each answer goes to its own
/// device as a [`CpToTun::Direct`] and is never stored: it is an account's
/// state at one moment, not something that happened to a resident.
fn answer_usage(cp: &Cp) {
    // A panic anywhere below would otherwise leave the check marked as
    // running, and every later ask would join a check that will never answer.
    // The devices already waiting stay listed, so the next check answers them.
    struct Release<'a>(&'a Cp);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let mut waiters = self
                    .0
                    .usage_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                waiters.running = false;
            }
        }
    }
    let _release = Release(cp);
    #[cfg(feature = "testing")]
    if cp
        .usage_panic_next
        .swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        panic!("a usage check panicked, because a test asked it to");
    }
    loop {
        let cfg = cp.usage.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let limits = crate::usage::check_all(&cfg, || cp.usage_now());
        let devices = {
            let mut waiters = cp.usage_waiters.lock().unwrap_or_else(|e| e.into_inner());
            let devices = std::mem::take(&mut waiters.asks);
            if devices.is_empty() {
                waiters.running = false;
                return;
            }
            devices
        };
        for device_id in devices {
            cp.queue(CpToTun::Direct {
                device_id,
                frame: frame("control", None, payload::USAGE_LIMITS, limits.to_body()),
            });
        }
    }
}

/// The strict read: the command, or the class of malformation to record.
///
/// The payload is accepted under `kind` only when its own action is the word
/// the table gives `kind` ([`CommandKind::accepts`]). That word is the kind's
/// own for every row but `CommandKind::DeployResponse`, whose payload signs
/// `deploy`; the table's row says so, so the check is right for that kind too,
/// though the table routes it to the updater and it never reaches an arm here.
fn read_command(
    body: &serde_json::Value,
    kind: CommandKind,
) -> Result<SignedAction, RefusalReason> {
    match SignedAction::from_signed_body(body) {
        Ok(action) if kind.accepts(&action) => Ok(action),
        // Signed for one action and delivered under another. The frame's kind
        // is outside the signature, so this is the envelope claiming something
        // the operator did not authorise — the check is load bearing and stays
        // whatever else changes here.
        Ok(_) => Err(RefusalReason::UnknownAction),
        // Which class of malformation it was is the error's own answer, and
        // deliberately not re-derived here: the trust boundary refuses the same
        // payloads and must report them in the same words, or the operator
        // reads two different accounts of one frame depending on which enforcer
        // saw it first.
        Err(err) => Err(err.reason()),
    }
}

/// Files a refusal against the session the frame named, so it reaches the
/// operator's account of that conversation.
///
/// The name is taken from the frame envelope, which nothing signed — sound
/// here for the reason it was not sound as a command's target: it decides only
/// which conversation a note is filed in, never what is done to one, and
/// `note_refusal` resolves it against the registry rather than trusting it. A
/// name the registry does not hold writes nothing.
fn note_refusal(
    cp: &Cp,
    model_id: Option<&str>,
    command: RefusedCommand,
    because: RefusalReason,
    nonce: Option<&str>,
) {
    match cp.note_refusal_carrying(model_id, command, because, nonce) {
        RefusalOutcome::Recorded => {}
        // Each of these has already said what it was, in `note_refusal`'s own
        // log, and none can be answered from here: a refusal naming no session,
        // or naming one the registry does not hold, has no trace to be written
        // into. Matched out rather than discarded, so that another answer
        // cannot be added without this deciding what to do about it.
        RefusalOutcome::NoSession | RefusalOutcome::NoSuchSession | RefusalOutcome::NotRecorded => {
        }
    }
}

/// The daemon's own stop mode from the wire's.
///
/// Two types rather than one: what a device may ask for, and what it means
/// when a field is absent or unreadable, is the wire's business and is settled
/// before this is reached.
fn stop_mode(mode: proto::action::StopMode) -> StopMode {
    match mode {
        proto::action::StopMode::Interrupt => StopMode::Interrupt,
        proto::action::StopMode::Stop => StopMode::Stop,
    }
}

/// The one shape a `stop`, a `resume` and a `forget` all answer with. Three
/// builders rather than one call site with a kind argument, because the kind is
/// what a reader matches on and each of the three is reached from somewhere
/// else.
fn command_ack(model_id: &str, nonce: &str, result: &str) -> payload::CommandAck {
    payload::CommandAck {
        model_id: model_id.to_string(),
        nonce: nonce.to_string(),
        result: result.to_string(),
    }
}

pub(crate) fn frame_for_ack(model_id: &str, nonce: &str, result: &str) -> Frame {
    frame(
        "control",
        Some(model_id),
        payload::STOP_ACK,
        command_ack(model_id, nonce, result).to_body(),
    )
}

/// Truthful chat outcome with correlation nonce and optional failure reason.
///
/// `delivered` and `reason` report *delivery* and nothing else. When text and
/// nonce parsed but later validation refuses the request, a false ack settles
/// the correlated send while the refusal trace carries the parser reason. An
/// envelope without a usable nonce cannot be correlated and receives only its
/// refusal record.
pub(crate) fn frame_for_chat_ack(
    model_id: &str,
    nonce: &str,
    delivered: bool,
    reason: Option<&str>,
) -> Frame {
    let ack = payload::ChatAck {
        model_id: model_id.to_string(),
        nonce: nonce.to_string(),
        delivered,
        // Written even when there is nothing to say, as an explicit null. The
        // app reads it only on a failure, so the value is never shown — but the
        // field is part of the shape both sides are written against.
        reason: reason.map(str::to_string),
    };
    frame("control", Some(model_id), payload::CHAT_ACK, ack.to_body())
}

/// The answer to a compact, correlated by the nonce the request carried.
///
/// `detail` is the harness's own sentence where there is one — a refused
/// compaction on Claude Code 2.1.251 answers "Not enough messages to compact.",
/// which says more than any word this side would put in its place.
pub(crate) fn frame_for_compact_ack(
    model_id: &str,
    nonce: &str,
    result: payload::CompactResult,
    detail: Option<&str>,
) -> Frame {
    let ack = payload::CompactAck {
        model_id: model_id.to_string(),
        nonce: nonce.to_string(),
        result,
        detail: detail.map(str::to_string),
    };
    frame(
        "control",
        Some(model_id),
        payload::COMPACT_ACK,
        ack.to_body(),
    )
}

/// The answer to a model switch, correlated by the nonce the request carried.
///
/// `detail` comes from whoever knew the reason and is never composed here. On a
/// `Refused` it is this control plane's own sentence, which distinguishes a
/// model the resident does not offer from a resident that offered no list at
/// all. On a `Failed` from a harness it is the harness's prose, carried for the
/// reason a compact's is: it says more than any word this side would put in its
/// place.
pub(crate) fn frame_for_harness_model_ack(
    model_id: &str,
    nonce: &str,
    result: payload::HarnessModelResult,
    detail: Option<&str>,
) -> Frame {
    let ack = payload::HarnessModelAck {
        model_id: model_id.to_string(),
        nonce: nonce.to_string(),
        result,
        detail: detail.map(str::to_string),
    };
    frame(
        "control",
        Some(model_id),
        payload::HARNESS_MODEL_ACK,
        ack.to_body(),
    )
}

/// Launch success carries an id; refusal carries the displayed reason. Neither
/// arm writes the other's field as a null: the app tells the two apart by
/// `result`, and an empty reason beside `started` is a sentence with nowhere to
/// go.
pub(crate) fn frame_for_launch_ack(nonce: &str, outcome: Result<&str, &str>) -> Frame {
    let ack = match outcome {
        Ok(model_id) => payload::LaunchAck {
            nonce: nonce.to_string(),
            result: "started".to_string(),
            model_id: Some(model_id.to_string()),
            reason: None,
        },
        Err(reason) => payload::LaunchAck {
            nonce: nonce.to_string(),
            result: "refused".to_string(),
            model_id: None,
            reason: Some(reason.to_string()),
        },
    };
    frame("control", None, payload::LAUNCH_ACK, ack.to_body())
}

/// Resume outcomes always carry the already-known model id.
pub(crate) fn frame_for_resume_ack(model_id: &str, nonce: &str, result: &str) -> Frame {
    frame(
        "control",
        Some(model_id),
        payload::RESUME_ACK,
        command_ack(model_id, nonce, result).to_body(),
    )
}

/// Forget carries the id that successful removal makes unqueryable.
pub(crate) fn frame_for_forget_ack(model_id: &str, nonce: &str, result: &str) -> Frame {
    frame(
        "control",
        Some(model_id),
        payload::FORGET_ACK,
        command_ack(model_id, nonce, result).to_body(),
    )
}

pub(crate) fn frame_for_cancel_native_ack(
    model_id: &str,
    native_generation: u64,
    nonce: &str,
    result: &str,
) -> Frame {
    frame(
        "control",
        Some(model_id),
        payload::CANCEL_NATIVE_ACK,
        payload::CancelNativeAck {
            model_id: model_id.to_string(),
            native_generation,
            nonce: nonce.to_string(),
            result: result.to_string(),
        }
        .to_body(),
    )
}

pub(crate) fn frame_for_forget_many_ack(
    nonce: &str,
    results: Vec<payload::ForgetManyResult>,
) -> Frame {
    frame(
        "control",
        None,
        payload::FORGET_MANY_ACK,
        payload::ForgetManyAck {
            nonce: nonce.to_string(),
            results,
        }
        .to_body(),
    )
}

/// Busy browse uses the normal listing-error response shape, token and all:
/// a refusal that cannot be matched to the tap that caused it is shown against
/// whichever folder the screen happens to be on.
pub(crate) fn frame_for_busy_listing(requested: &str, nonce: Option<&str>) -> Frame {
    frame(
        "control",
        None,
        payload::LISTING,
        refused_listing(
            requested,
            "the server is too busy to read a directory right now",
            nonce,
        )
        .to_body(),
    )
}

/// A listing that answers a browse without having read anything.
///
/// `root` and `here_sessions` are left out rather than zeroed. A breadcrumb
/// trail drawn from an invented root points somewhere the operator cannot go,
/// and "no residents here" is a claim a reply that never read the directory
/// cannot make. `path` is the request as asked for, since nothing resolved it.
fn refused_listing(requested: &str, error: &str, nonce: Option<&str>) -> payload::Listing {
    payload::Listing {
        path: requested.to_string(),
        parent: None,
        root: None,
        here_sessions: None,
        entries: Vec::new(),
        error: Some(error.to_string()),
        nonce: nonce.map(str::to_string),
    }
}

//! Dispatches inbound tunnel frames onto bounded workers, and builds every
//! ack this control plane sends back for them.
//!
//! `dispatch` is the single entry point for a frame from the tunnel. It
//! validates and routes the kinds a device may send (the match arms are the
//! list, and no count is written here because nothing would update it). It
//! answers capacity refusals inline and passes everything else to one of
//! [`super::MAX_INBOUND_WORKERS`] worker threads, so a slow harness or a busy
//! registry cannot delay the reader loop, which must keep serving the
//! heartbeat and the stop path. The frame builders below it, from
//! [`frame_for_ack`] to [`frame_for_busy_listing`], produce what the phone and
//! `tunneld` parse, so the `result` words are wire vocabulary and must not be
//! reworded.
//!
//! **Some answers are deliberately sent without being published.** A `read`
//! returns content from inside one resident's working directory, and
//! [`serve_read`] sends it as a [`CpToTun::Direct`]: to one device, never
//! stored. [`answer_usage`] answers a `usage_limits` the same way, because an
//! account's state at one moment belongs in no trace. `super::launch_models`
//! answers a `launch_models` directly too, because the picker requests the
//! offers again each time it opens. `super::write_file` answers each part of
//! a save directly, because what a save did to a file belongs to the device
//! that saved it. A `resolve_paths` answer is also direct,
//! because paths derived from files belong only to the requesting device.
//! Everything else here is published, which stores the frame in the
//! control-channel log and broadcasts it to every device subscribed to
//! `control`. For file contents that would mean a permanent copy in the trace
//! store, sent over every other phone's link. This file does not build the
//! `approval_ack`: only the ack path in `approvals.rs`, which holds the
//! pending map the ack describes, emits it, built from
//! `proto::payload::ApprovalAck` with its vocabulary documented there.
//!
//! **Every body these builders send is a `proto::payload` type, never a
//! hand-written `serde_json::json!`.** Without a shared type, an ack's shape
//! is stated only by the call site that builds it and the code that reads it,
//! and a field renamed, dropped or added here reaches the phone as a screen
//! that renders nothing, with no check across the two languages. The kind
//! each builder writes is the constant its type declares, not a repeated
//! string literal, so a kind cannot be misspelled. The type system does not
//! pair a kind with a body shape, though, so the tests still check that each
//! builder writes the right body under its kind.
//!
//! The envelope is unaffected and stays a `Frame` with a JSON body. These
//! types apply only *after* rejoin: below every kind, the store splits a large
//! record into `{"chunk": …}` pieces and replaces an oversized one with a
//! marker, so a strict per-kind parse anywhere on that path would reject a
//! piece. That caused a defect where a large record could be read after
//! reopening a session but never arrived live.
//!
//! **A signed command is read only from the bytes its signature covers.**
//! [`signed_command`] parses the payload with the same type `tunneld` used to
//! accept the frame at the trust boundary. The second parse is not redundant:
//! the link between the two processes is a loopback socket with no
//! authentication of its own, so neither daemon may be the only enforcer. A
//! payload that cannot be parsed is refused and recorded, never completed
//! from the frame's unsigned routing fields: a target taken from outside the
//! signature would let a signature over "stop something" authorise a kill of
//! whatever the envelope named.
//!
//! Every function here is a free function taking `cp: &Cp` (or `&Arc<Cp>`,
//! where a spawned worker needs its own owning clone), unlike `approvals.rs`,
//! `trace.rs` and `shims.rs`, which add `impl Cp` methods. None of them opens
//! a registry transaction directly. Each reaches the registry only through
//! another `Cp` method (`stop_resident`, `resume_resident`, `forget_resident`,
//! `record_trace`, `list_dir`, `note_refusal`) that opens its own
//! transaction, so this file adds no site for
//! `scripts/check-registry-closures.mjs` to check.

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

/// Routes one inbound tunnel message. History and tail replies are served
/// inline. Every other kind is validated here and passed to a bounded worker
/// thread, so a slow harness or a busy registry cannot delay the reader
/// loop.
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
            let started = std::time::Instant::now();
            // The reply is a frame- and byte-bounded prefix of durable history,
            // and the caller pages for the rest.
            let frames = cp.store.range_page(
                &channel,
                from_seq,
                to_seq,
                from_part,
                MAX_HISTORY_FRAMES,
                MAX_HISTORY_BYTES,
            )?;
            let read = started.elapsed();
            if tracing::enabled!(tracing::Level::TRACE) {
                tracing::trace!(
                    %channel,
                    from_seq,
                    to_seq,
                    records = frames.len(),
                    json_bytes = frames
                        .iter()
                        .map(|f| serde_json::to_string(f).map_or(0, |s| s.len()))
                        .sum::<usize>(),
                    read_us = read.as_micros() as u64,
                    "a history page was served"
                );
            }
            if let Some(last) = frames.last() {
                // More remains to fetch when the range continues past this
                // page's last record, or when that record is a piece whose
                // later pieces are not yet sent.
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
            // Only `tunneld` reads `ask`. It is returned unchanged so the
            // answer is routed to the connection that asked.
            cp.queue(CpToTun::History {
                device_id,
                channel,
                frames,
                ask,
            });
        }
        // `tunneld` refused a frame at the trust boundary and reports it here,
        // so the refusal becomes a record in the operator's trace. The frame
        // itself is not forwarded, because the boundary that stops a malformed
        // command does not pass it one hop further. There is therefore nothing
        // to act on or check: only the fact of the refusal arrives, with a
        // reason from a closed set.
        //
        // `device_id` is deliberately dropped. A trace record says what
        // happened to a session, not which device did it, like every other
        // record in the trace.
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
        // signature covers. The reservation is made here, on the reader thread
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
                // Answered with the existing refusal for an app that could
                // not start, sent to the connection that opened it, so the
                // screen reports it now instead of waiting for its deadline.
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
        // Unsigned, because it can only close what a signed open started. The
        // reader thread only updates bookkeeping. Any stop it causes runs on a
        // supervisor thread, never on the reader, which carries `stop_ack`.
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
        // Bookkeeping only. If the grace period passes, the stop runs on a
        // worker.
        TunToCp::ConnectionGone { conn } => cp.apps.connection_gone(conn),
        // The stop runs on a supervisor thread.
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
            // The channel's bounds are read before the tail, so the span this
            // reply omits is reported from the store's actual lowest sequence
            // rather than assumed to begin at 1.
            let bounds = cp.store.seq_bounds(&channel)?;
            let top = bounds.map_or(0, |(_, hi)| hi);
            // A page's byte budget is spent from the oldest record of the
            // tail forward, so a tail of large records can exhaust it before
            // the newest record. The newest records are what a phone opens a
            // session to read, and their absence would be unmarked, because
            // the marker below describes only older records. The loop asks
            // again for only as many records as fit. That count is strictly
            // smaller on each pass, so it ends after a few reads with a reply
            // that reaches the top of the channel.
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
                    // The oldest sequence worth offering: one the store still
                    // holds, and never at or below `after_seq`, which the
                    // subscriber already has.
                    let floor = lo.max(after_seq.saturating_add(1));
                    // One past the newest sequence this reply omits: the
                    // first record it carries, or, when it carries none, one
                    // past the newest the store holds.
                    let ceiling = frames.first().map_or(hi.saturating_add(1), |f| f.seq);
                    if floor < ceiling {
                        (floor, ceiling - 1)
                    } else {
                        // Nothing older exists. A span reported for records
                        // that were never written would be a marker the phone
                        // can never clear, because every range request for it
                        // returns empty.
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
                // Returned unchanged, as in the `RangeRequest` arm.
                ask,
            });
        }
        TunToCp::Inbound { device_id, frame } => return inbound(cp, device_id, frame),
    }
    Ok(())
}

/// Executes one command a device sent, as `tunneld` forwarded it.
///
/// The kind is parsed with [`CommandKind::from_wire`] and its route read from
/// [`CommandKind::spec`], so this daemon executes the table's `ControlPlane`
/// rows and nothing else. An unknown kind and a command the table routes
/// elsewhere are both refused to the sending device by nonce: either was
/// verified and its nonce spent at the boundary, and ignoring it would leave
/// the phone waiting for its deadline with no error anywhere. The `match`
/// below has no catch-all arm, so a kind added to the table but not handled
/// here fails to compile.
///
/// Every arm runs on the reader thread and returns at once: anything that can
/// block is passed to a worker, and the stop arm never waits for one.
fn inbound(cp: &Arc<Cp>, device_id: String, frame: Frame) -> anyhow::Result<()> {
    let Some(kind) = CommandKind::from_wire(&frame.kind) else {
        // `tunneld` forwarded a kind that is not a command. It is refused to the
        // sending device, so a signed command verified and spent at the
        // boundary is not silently ignored.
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
            // Every field that determines this stop is read from the bytes
            // the signature covers, above all the target, which names the
            // resident to be killed.
            let Some(SignedAction::Stop(stop)) =
                signed_command(cp, &device_id, &frame, CommandKind::Stop)
            else {
                // `signed_command` returned `None` and has refused and
                // recorded the command. A different action cannot be returned,
                // because the parse compared the payload's action with this
                // arm's kind. If it ever were, dropping the frame is the safe
                // failure.
                return Ok(());
            };
            let model_id = stop.model_id;
            let mode = stop_mode(stop.mode);
            // Here the nonce only correlates acknowledgements. Replay was
            // already refused when `signed_command` spent it.
            let nonce = stop.nonce;
            if cp.dispatch.join_stop_in_flight(&model_id, mode, &nonce) {
                return Ok(());
            }
            let Some(slot) = cp.take_worker_slot() else {
                // Refused immediately, so the stop acknowledgement arrives
                // before the phone's deadline.
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many stops are already running; this one was not carried out"
                );
                // Releases the in-flight mark, because this stop will not
                // run, and acks every stop that joined it.
                let mut nonces = vec![nonce];
                nonces.extend(cp.dispatch.finish_stop_in_flight(&model_id, mode));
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
            // Read from the bytes the signature covers, like a stop, above all
            // the target, whose conversation is compacted.
            let Some(SignedAction::Compact(compact)) =
                signed_command(cp, &device_id, &frame, CommandKind::Compact)
            else {
                return Ok(());
            };
            // The reader continues immediately. The write to the resident's
            // shim runs on a worker thread, as in `deliver_chat`.
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal is still acked, or the sheet would wait
                // for an answer that never comes.
                //
                // `Failed` rather than `Refused`: on that screen `Refused` and
                // its sentence come from the harness, while this refusal comes
                // from the server. Labelling it `Refused` would attribute the
                // sentence to the model.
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
            // Read from the bytes the signature covers, target included, as
            // for a compact: the target is the resident whose model changes.
            let Some(SignedAction::SetHarnessModel(set)) =
                signed_command(cp, &device_id, &frame, CommandKind::SetHarnessModel)
            else {
                return Ok(());
            };
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal is still acked, or the sheet would wait
                // for an answer that never comes.
                //
                // `Failed` rather than `Refused`, which matters more here than
                // for a compact: `Refused` is this control plane's word for a
                // model the resident does not offer, and its sentence describes
                // the operator's session. This refusal means the server is
                // busy, and labelling it `Refused` would point the operator at
                // the wrong cause.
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
            // have, and the target decides which resident receives it, so it
            // is read from inside the signature like every other field here.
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
                // Only these two signed subtypes can answer a pending request,
                // and a phone that sends no subtype gets the default,
                // `HarnessPermission`.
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
            // An absent reply becomes an empty one, which the decision path
            // treats the same: both are an answer with no text for the
            // model.
            let reply = answer.reply.unwrap_or_default();
            // Kept separate from `reply` all the way to the harness. A note
            // joined into the reply here would be split again at `", "` by the
            // adapter, which assigns each piece to the question whose option
            // it matches.
            let note = answer.note;
            let offered = answer.suggestion;
            // The reader continues immediately. The write to the resident's
            // shim runs on one of a bounded number of worker threads, so a
            // harness that has stopped reading cannot block the link.
            let Some(slot) = cp.take_worker_slot() else {
                // Nothing was answered, so the request is still pending and
                // the same tap can be retried.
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
            // Chat is authenticated by the enrolled device's Noise session, not
            // a per-frame signature, and writes text into the live harness.
            let model_id = frame.model_id.clone().unwrap_or_default();
            // Parsed strictly, because chat writes into the operator's own
            // conversation. With `unwrap_or_default`, a body with no `text`
            // would become an empty message delivered to the model and written
            // to the trace as something the operator said, with no fault
            // reported anywhere.
            //
            // Unknown fields are tolerated. Only a *signed* payload rejects
            // them, because there a field the signer wrote and the server
            // ignored changes the meaning of what was signed. Rejecting them
            // here would make every additive change to this body a protocol
            // version bump, and a bump leaves the app unusable until it is
            // force-closed.
            //
            // An *empty* string is deliberately still deliverable. The rule is
            // only that the field is present and a string.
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
                    // A readable nonce means the phone is waiting for this
                    // send, so it is acked as not delivered. No reason is sent,
                    // because the phone has its own sentence for an
                    // undelivered chat.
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
            // The nonce matches a delayed acknowledgement to its send.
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
            // The reader continues immediately. The write to the resident's
            // shim runs on one of a bounded number of worker threads (see
            // `deliver_chat`).
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal must ack, or the chat stays outstanding
                // on the phone indefinitely.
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
            // Browse is authenticated by the Noise session, unsigned,
            // read-only, and contained in the browsable root.
            let path = frame
                .body
                .as_ref()
                .and_then(|b| b.get("path"))
                .and_then(|p| p.as_str())
                .unwrap_or("")
                .to_string();
            // The correlation token, returned on the listing that answers this
            // browse. A directory read runs on a worker over a possibly slow
            // filesystem, so two browses sent close together are answered in
            // the order they finish, and without the token the caller cannot
            // tell which folder a reply is for. A device built before the
            // token sends none, and then the reply carries none either.
            let nonce = frame
                .body
                .as_ref()
                .and_then(|b| b.get("nonce"))
                .and_then(|n| n.as_str())
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            // The reader continues immediately, because a filesystem read on
            // a slow disk must not block the link.
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal is answered, because the phone has no
                // browse deadline and would otherwise show an empty listing
                // indefinitely.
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
                // Busy is sent directly too: the disk was not read, and nothing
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
            // A read is authenticated by the Noise session and unsigned, like
            // `browse`, and contained in a root like it, but the root is one
            // resident's working directory rather than the browsable tree.
            //
            // `tunneld` took `device_id` from the session it authenticated.
            // That matters most here: a read's answer carries the operator's
            // file contents, so a body that could name its own recipient
            // would let one enrolled phone have a file sent to another's
            // link.
            let body = frame.body.as_ref();
            let read_str = |field: &str| body.and_then(|b| b.get(field)).and_then(|v| v.as_str());
            // The session id is returned so the phone can show the answer on
            // the screen that asked, and `read.rs` sizes a window to fit a
            // frame carrying at most `MAX_STAMPED_BYTES` of it. Unlike the
            // nonce, this field is not bounded at the boundary, which forwards
            // a read body unexamined, so a longer id is not returned at all
            // rather than enlarging a frame after it was sized. Such an id
            // names no session anyway, because registry ids are far shorter,
            // so the answer is a refusal correlated by the nonce.
            let model_id = read_str("model_id")
                .filter(|m| m.len() <= crate::read::MAX_STAMPED_BYTES)
                .unwrap_or("")
                .to_string();
            let path = read_str("path").unwrap_or("").to_string();
            // The correlation token, returned on the answer to this read, for
            // the same reason as in `browse`: a filesystem read runs on a
            // worker, and two reads sent close together are answered in the
            // order they finish. A device that sends none gets none back.
            let nonce = read_str("nonce")
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            // `offset` is only where in a file to start. A read with an offset
            // asks for a window there. A read without one may be for a window
            // or a listing, which `serve_read` decides from the filesystem,
            // because the operator types one path field for both and the phone
            // cannot tell a file from a directory by the path text. Absent and
            // zero differ (zero explicitly asks for the start of a file), which
            // is why the field is optional on the wire rather than
            // defaulted.
            let want = match body.and_then(|b| b.get("offset")) {
                None | Some(serde_json::Value::Null) => Want::Unresolved,
                Some(offset) => match offset.as_u64() {
                    Some(offset) => Want::Window(offset),
                    // The field is present, so a window was asked for, but its
                    // value is not a usable offset. It is answered as an
                    // unreadable window rather than silently turned into a
                    // listing the device did not ask for, and answered here,
                    // because it needs no worker.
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
            // The reader continues immediately, because a filesystem read on a
            // slow disk must not block the link.
            let Some(slot) = cp.take_worker_slot() else {
                // A capacity refusal is answered at once, rather than leaving
                // the screen that asked empty until the phone's read deadline
                // (`pendingReads` in `pwa/src/connection/conn-files.ts`) expires.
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
                        // Retryable, and the word must say so: `unreadable`
                        // describes the file and would make the operator give
                        // up on a readable one. `busy` is the word resume and
                        // forget already use for this condition.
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
            // A page of the conversation of a Claude Code process found running
            // inside a resident. Unsigned like `read`, for the same reason: it
            // reads a file written by one of the operator's own sessions, and
            // `tunneld` took `device_id` from the session, so the answer goes
            // only to the phone that asked.
            let body = frame.body.as_ref();
            let read_str = |field: &str| body.and_then(|b| b.get(field)).and_then(|v| v.as_str());
            // Bounded like a read's, for the same reason: the page budget is
            // computed for an id of at most this length, so a longer one is
            // not returned. Found ids are far shorter, so such an id names
            // nothing anyway.
            let model_id = read_str("model_id")
                .filter(|m| m.len() <= crate::read::MAX_STAMPED_BYTES)
                .unwrap_or("")
                .to_string();
            // `tunneld` refuses a longer nonce before it reaches this point. One
            // that arrives by another route is not returned on a frame whose
            // size was computed without it.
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
            // repeats the request every few seconds while the conversation is
            // open, so it runs on a worker, never on the reader.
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
            // Signed because answering it starts harness processes. Checked
            // here for freshness and single use independently of `tunneld`,
            // like every signed command. It has no target, so no other field
            // is read.
            let Some(SignedAction::UsageLimits(_)) =
                signed_command(cp, &device_id, &frame, CommandKind::UsageLimits)
            else {
                return Ok(());
            };
            ask_usage(cp, device_id);
        }
        CommandKind::LaunchModels => {
            // Signed because answering starts a harness: Claude for its catalogue, Codex for its row. Checked
            // here for freshness and single use like every signed command,
            // with the row read from inside the signature. Never answered on
            // the reader thread (see `launch_models::ask`).
            let Some(SignedAction::LaunchModels(asked)) =
                signed_command(cp, &device_id, &frame, CommandKind::LaunchModels)
            else {
                return Ok(());
            };
            let row = super::launch_models::row_for(asked.harness, asked.provider.as_deref());
            super::launch_models::ask(cp, device_id, row, asked.nonce);
        }
        CommandKind::WriteFile => {
            // Signed, unlike `read`, because it changes a file the operator
            // owns. Every field, the resident and the path above all, is read
            // from the bytes the signature covers, and `tunneld` took
            // `device_id` from the session, so the answer, and the upload a
            // part continues, belong to the device that sent it. Held parts
            // are appended here on the reader, which is cheap; the write runs
            // on a worker (see `write_file::receive`).
            let Some(SignedAction::WriteFile(part)) =
                signed_command(cp, &device_id, &frame, CommandKind::WriteFile)
            else {
                return Ok(());
            };
            super::write_file::receive(cp, device_id, part);
        }
        CommandKind::Preview => {
            // Signed, unlike `read`, although both only read a file. A read's
            // answer is sent over the Noise session that asked for it, but a
            // preview mints a **URL**, and anyone holding that URL can read
            // the file with no session. So the path is read from the bytes the
            // signature covers, like every other command that creates
            // authority.
            //
            // `tunneld` took `device_id` from the session it authenticated. It
            // decides who receives the token and whose previous token this one
            // retires, and neither may come from the frame body: a device that
            // could name the recipient could choose who receives a
            // capability.
            let Some(SignedAction::Preview(preview)) =
                signed_command(cp, &device_id, &frame, CommandKind::Preview)
            else {
                return Ok(());
            };
            let model_id = preview.model_id;
            let path = preview.path;
            let nonce = preview.nonce;
            // No socket to pass the descriptor to. Only a `CpConfig` built in
            // code can lack one, since a config file without the key gets the
            // derived default. The check is here rather than on the worker, so
            // such a server does not use a worker slot per tap.
            let Some(socket) = cp.preview_socket() else {
                tracing::warn!(
                    model_id,
                    "a device asked to preview a file on a server with no preview socket \
                     configured; nothing was minted"
                );
                refuse_preview(cp, device_id, nonce, "unavailable");
                return Ok(());
            };
            // The reader continues immediately. Opening and verifying the file
            // runs on a worker, as for a read, so a slow disk cannot delay the
            // heartbeat or the kill path.
            let Some(slot) = cp.take_worker_slot() else {
                tracing::warn!(
                    model_id,
                    in_flight = MAX_INBOUND_WORKERS,
                    "too many inbound frames are already being handled; a preview was not minted"
                );
                refuse_preview(cp, device_id, nonce, "unavailable");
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
            // so the path and the `create` flag are read from the signed bytes.
            // A `create` read from anywhere else and defaulted to `false` when
            // unreadable would let a launch proceed on a value nobody sent.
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
            // Read from inside the signature, like the path and the flag, and
            // never from the unsigned frame around it. A payload naming no
            // harness is a Claude launch: a phone built before the field
            // existed signs one, and Claude was then the only harness.
            let harness = launch.harness;
            // Both also read from inside the signature: the provider serving
            // the model decides where the operator's text is sent.
            let provider = launch.provider;
            let harness_model = launch.harness_model;
            let Some(slot) = cp.take_worker_slot() else {
                // The capacity refusal states that the launch was not
                // attempted.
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
            // target is read from the signed bytes. An absent target defaulted
            // to an empty string would produce an answer about a session nobody
            // named, which the operator would read as being about the session
            // on screen.
            let Some(SignedAction::Resume(resume)) =
                signed_command(cp, &device_id, &frame, CommandKind::Resume)
            else {
                return Ok(());
            };
            let model_id = resume.model_id;
            let prompt = resume.prompt;
            let nonce = resume.nonce;
            let Some(slot) = cp.take_worker_slot() else {
                // No state was read and nothing was attempted, so the result
                // is `busy`.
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
                // Nothing was inspected or removed, so the result is the
                // retryable `busy`.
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
            // A list consisting only of repetitions of one id is ambiguous, so
            // it is acknowledged without deleting anything.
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
        CommandKind::Diagnostics => {
            if let Ok(daemon) = cp.daemon() {
                daemon
                    .diagnostics()
                    .admit(&device_id, frame, std::time::Instant::now());
            }
        }
        // Routed elsewhere by the table, so refused above. Listed rather than
        // matched by a wildcard, so a kind added to the table must be placed
        // here or given its own arm.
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
        | CommandKind::DeployCommit
        | CommandKind::DeployDecline => not_for_this_daemon(cp, device_id, &frame),
    }
    Ok(())
}

/// Refuses a command the table routes to another process: a deploy, an
/// enrolment, a root approval, a revoke, dictation, an app frame or one
/// `tunneld` answers itself. None may be executed here, and its arrival means
/// the boundary forwarded something it should not have, so the refusal is
/// logged for the operator and sent to the device by its nonce.
fn not_for_this_daemon(cp: &Cp, device_id: String, frame: &Frame) {
    tracing::warn!(
        kind = %frame.kind,
        %device_id,
        "a forwarded command is not for this daemon; refused"
    );
    refuse_request(cp, device_id, &frame.kind, refused_nonce(frame));
}

/// The nonce that correlates a refusal of `frame`: `body.nonce`, or else the
/// `nonce` inside a signed `body.payload`, the same two places `tunneld` reads
/// to route an answer back to the connection that asked.
///
/// Kept only when the app could have sent it: non-empty and no longer than
/// `MAX_NONCE_BYTES`, since the refusal returns it. Without one nothing is
/// sent, and the phone's own deadline ends the request.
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

/// Tells the device that sent `command`, by its nonce, that the command was
/// not executed, so the pending request ends now with the outcome its deadline
/// would have produced. The reason goes only to the caller's log line, never
/// onto the wire.
fn refuse_request(cp: &Cp, device_id: String, command: &str, nonce: Option<String>) {
    let Some(nonce) = nonce else {
        return;
    };
    cp.queue(CpToTun::Direct {
        device_id,
        frame: frame_for_request_refused(command, nonce),
    });
}

/// The specific answer uses the nonce route; the following generic refusal
/// ends the same request immediately on clients predating preview_refused.
fn refuse_preview(cp: &Cp, device_id: String, nonce: Option<String>, reason: &str) {
    let Some(nonce) = nonce.filter(|n| !n.is_empty() && n.len() <= payload::MAX_NONCE_BYTES) else {
        return;
    };
    let body = payload::PreviewRefused {
        nonce: nonce.clone(),
        reason: reason.into(),
    };
    cp.queue(CpToTun::Direct {
        device_id: device_id.clone(),
        frame: frame("control", None, payload::PREVIEW_REFUSED, body.to_body()),
    });
    refuse_request(cp, device_id, "preview", Some(nonce));
}

fn stop_and_ack(cp: &Cp, model_id: String, mode: StopMode, nonce: String) {
    let result = match cp.stop_resident(&model_id, mode) {
        Ok(result) => result,
        Err(err) => {
            // An error is acked as `failed`, so every stop still gets an
            // acknowledgement.
            tracing::warn!(model_id, error = %err, "the stop could not be carried out");
            "failed"
        }
    };
    // Cleared before publishing, so a later stop cannot join a completed one.
    let mut nonces = vec![nonce];
    nonces.extend(cp.dispatch.finish_stop_in_flight(&model_id, mode));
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

fn resume_and_ack(cp: &Cp, model_id: String, prompt: Option<String>, nonce: String) {
    let result = match cp.resume_resident(&model_id, prompt) {
        Ok(result) => result,
        Err(err) => {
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

/// Runs a forget on a worker thread. Only a completed removal of trace and
/// record returns `forgotten`. `not-found` means no record exists, and every
/// other result leaves a record the caller can retry.
fn forget_and_ack(cp: &Cp, model_id: String, nonce: String) {
    let result = match cp.forget_resident(&model_id) {
        Ok(result) => result,
        Err(err) => {
            // An error is acked as `failed`, and the log keeps the detail of
            // any partial failure.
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
/// the device sent them. A parent listed with its children is processed after
/// them, so one request clears a stopped tree. A descendant omitted from the
/// request, or refused by its own checks, still exists when the parent is
/// processed, and the parent is then refused with `has-children`. The order
/// only schedules the work: each independent row and nested native parent
/// goes through `forget_resident`, and a large set of terminal native leaves
/// is revalidated together under the same gates so its durable stores are
/// replaced once. Nothing outside the signed list is touched.
fn forget_many_and_ack(cp: &Cp, model_ids: Vec<String>, nonce: String) {
    let order = match cp.removal_order(&model_ids) {
        Ok(order) => order,
        Err(error) => {
            // Request order is still safe: at worst a parent is refused
            // because a child was not yet removed.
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
            // Each admitted record has its own durable retirement tombstone,
            // so the loop below completes it safely even when the combined
            // store replacement failed.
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

/// Runs the bounded shim write on a worker thread, so chat cannot delay stop
/// frames.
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
    // Only a delivered chat is recorded, so the trace cannot contradict the
    // ack.
    if delivered {
        if let Err(err) =
            cp.record_trace(&model_id, crate::adapter::user_message_trace_value(&text))
        {
            // A trace failure does not change the delivery outcome in the
            // ack.
            tracing::warn!(model_id, error = %err, "a delivered chat could not be recorded in the trace");
        }
    }
    // The ack reports delivery explicitly, and the nonce correlates a delayed
    // or replayed ack.
    if let Err(e) = cp.publish(frame_for_chat_ack(
        &model_id,
        &nonce,
        delivered,
        reason.as_deref(),
    )) {
        tracing::warn!(model_id, error = %e, "could not publish a chat ack");
    }
}

pub(crate) const COMPACT_DELIVERY_FAILED: &str = "Compacting may not have run. Try again.";

/// Sends a compact to the resident's shim, and acks only a failure.
///
/// A successful send acks *nothing* here. The instruction has been delivered,
/// not executed: the outcome returns from the shim as `CompactOutcome` and is
/// acked there, or the deadline sweep acks `Unanswered`. Acking success here
/// would report a compaction when only a pipe write happened.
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
            Some(COMPACT_DELIVERY_FAILED),
        )) {
            tracing::warn!(model_id, error = %err, "an undelivered compact could not be acked");
        }
    }
}

/// The sentence for a model this resident does not offer.
///
/// Separate from [`NO_LIST_REPORTED`] because the remedies differ: here the
/// session's list does not contain the name, and another name from the same
/// sheet works.
const NOT_ON_THE_LIST: &str = "That model is not one this session offers.";

/// The sentence for a resident that has not said which models it offers.
///
/// The remedy here is different: a shim built before this instruction existed
/// never reports a list, so the session must be stopped and started. Using
/// either sentence for the other case points the operator at the wrong fix.
///
/// **"Yet" and "if" are both necessary.** An older shim is the common cause
/// and the only one worth naming, but not the only one. A Codex resident gets
/// its model and its list from two replies in no fixed order, so between them
/// it has reported a model and no list, and a resident whose harness returned
/// an empty list also gets this sentence. An unhedged "sessions started
/// before the last update never will" would state a cause the control plane
/// cannot determine, to an operator whose session may report its list a
/// moment later. The hedge keeps the sentence true in every case that
/// reaches it while still naming the only remedy that helps.
const NO_LIST_REPORTED: &str = "This session has not said which models it offers yet. \
If it was started before the last update it never will — stop and start it to change the model.";

/// Sends a model switch to the resident's shim, and acks only a refusal
/// decided here or a failure.
///
/// A successful send acks *nothing* here, as for a compact. The instruction
/// has been delivered, not applied: the outcome returns from the shim as
/// `HarnessModelOutcome` and is acked there, or the deadline sweep acks
/// `Unanswered`. Acking success here would report a model change when only a
/// pipe write happened.
///
/// **This is the only producer of `Refused`**, and it is sent in the ack
/// rather than as a `refused` record in the trace. The phone is waiting on a
/// nonce, and a record without one would leave the sheet waiting for an
/// answer that never comes.
///
/// The list is checked before any harness is asked, and a resident that
/// reported no list refuses every model, as an empty `pinned_signers` refuses
/// every signer. Guessing a list for a resident that offered none would send
/// an unchecked string to a harness.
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

/// The fields of a signed launch, read from the signed bytes.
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
            // The whole error chain is logged: the phone is sent only the
            // outermost message, and the log is where the operator finds the
            // underlying cause.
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
    // Recorded after the ack, so the file write never delays the launch's
    // answer.
    if let Some((row, model)) = used {
        cp.usage.launch_models().record(row, &model);
    }
}

/// Answers a browse, including a failed one, so the caller is never left
/// without a reply.
///
/// Both answers, the listing and the refusal, return the browse's token,
/// because a caller is most likely to attribute a refusal to the wrong
/// folder.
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
            reason: None,
            // The browse's token, or none for a device that sent none. An
            // invented token would match no request the caller made.
            nonce: nonce.map(str::to_string),
        },
        Err((reason, err)) => refused_listing(requested, &err.to_string(), reason, nonce),
    };
    if let Err(err) = cp.publish(frame("control", None, payload::LISTING, listing.to_body())) {
        tracing::warn!(error = %err, "a directory listing could not be published");
    }
}

/// What a `read` asked for.
///
/// Two answers, the names inside a directory or a window of one file's text,
/// and three ways of asking. A read with an offset asks for a window there. A
/// read without one names a path without saying what kind of entry it is,
/// which is all a typed path can say, and [`resolve_want`] decides it from the
/// filesystem before anything is read.
///
/// [`Want::Unresolved`] is not a third answer. It reaches
/// [`frame_for_refused_read`] only when a refusal happens before the
/// filesystem could be checked (a session that does not resolve, no free
/// worker), and is refused there in the shape used for a read with no offset:
/// a listing carrying an error sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Unresolved,
    Listing,
    Window(u64),
}

/// Decides whether a read with no offset asks for a listing or a window.
///
/// The only place where the filesystem, rather than the presence of `offset`,
/// decides. By the operator's approved design the explorer has one path field
/// for both uses: a path naming a file opens the reader, a path naming a
/// directory lists it. Only the server can tell which: the phone has a
/// string, and an extension or a trailing slash is a guess about a filesystem
/// it cannot read. Deciding on the phone would cost a listing that returns an
/// error and a second read to correct it, an error on screen for the most
/// ordinary use of a path field.
///
/// A path that is not a regular file (absent, a directory, outside the root)
/// resolves to a listing, and `read.rs` then refuses it with its existing
/// vocabulary. Nothing decided here changes what a refusal says.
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
/// control-channel log, which is kept until the trace cap evicts it and is
/// read whole into memory the first time the channel's sequence is derived
/// after a restart. It then passes the frame to the hub as a `Deliver`, which
/// is broadcast to every device subscribed to `control`. Answering a read
/// that way would store the operator's file contents in that log and send
/// one phone's reading over every other phone's link. `Direct` exists for
/// exactly this: one device, nothing stored.
///
/// Both answers, the contents and every refusal, are sent the same way, for
/// the reason `serve_browse` sends its refusals: without an answer, the
/// screen that asked waits until the phone's read deadline expires.
fn serve_read(
    cp: &Cp,
    device_id: String,
    model_id: String,
    requested: String,
    want: Want,
    nonce: Option<&str>,
) {
    // The registry transaction ends before any filesystem work below begins:
    // `session_file_root` returns a path and holds no lock. A slow read under
    // that lock would block every other `with` caller, including the stop
    // path, which writes its intent to the registry *before* the kill, so the
    // kill switch would wait.
    let root = cp.session_file_root(&model_id).and_then(|access| {
        crate::read::session_root(&access.root).map(|root| (root, access.native))
    });
    // Returns the resolved `Want` as well as the answer, because a read whose
    // kind the filesystem decided must be refused in that shape: a window too
    // large for the link is a window that could not be sent, not a directory
    // that could not be listed.
    let (want, answer) = match root {
        Ok((root, native)) => {
            let want = resolve_want(&root, &requested, want);
            let answer = match want {
                // `resolve_want` never returns `Unresolved`, so a listing is
                // the only possible answer for this unreachable case.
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
            // Which failure it was (no such session, or a working directory
            // that no longer exists) goes to the operator's log. The device is
            // told only that it could not be read, as `read.rs` does for a
            // path: "permission denied" and "does not exist" disclose
            // different filesystem states, and a device gets neither.
            tracing::warn!(
                model_id,
                error = %err,
                "a device asked to read inside a session whose directory could not be resolved"
            );
            let native = cp.native_file_metadata(&model_id).ok().flatten();
            let refusal_sentence = if native.is_some() {
                "native file access is unsupported or its execution-owner authority is unverified"
            } else {
                SESSION_DIRECTORY_UNREADABLE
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

/// Opens the file a device asked to preview, passes the descriptor to
/// `tunneld`, and then announces the token that redeems it.
///
/// **The order matters, but it narrows the race rather than closing it.**
/// `hand_over` returns when `sendmsg` succeeds, which means the descriptor is
/// in the receiving socket's buffer, *not* that `tunneld` has read it and
/// stored the token, and the announcement travels over a different socket
/// with no ordering relative to that one. A phone can therefore in principle
/// hold a URL the tunnel cannot redeem yet. That requires a TLS round trip, a
/// render and a GET to finish before one local task switch, so it is very
/// unlikely but possible, and nothing here would report it.
///
/// The symptom is worth recording, because nothing recovers from it: the GET
/// gets a bare 404 inside a `sandbox=""` frame, whose contents the app cannot
/// inspect, and nothing fetches again. The reverse order would make that the
/// normal outcome of a first request, a blank page indistinguishable from an
/// empty file, which is why this order is kept.
///
/// A refusal carries its cause to the requesting connection, followed by a
/// generic refusal for older clients. Requests without a nonce cannot be
/// correlated and receive neither answer. The phone retains its deadline for
/// a lost answer even though known server failures now answer immediately.
fn mint_preview(
    cp: &Cp,
    device_id: String,
    model_id: String,
    requested: String,
    socket: std::path::PathBuf,
    nonce: Option<String>,
) {
    // The registry transaction ends before any filesystem work begins, for
    // the same reason as in `serve_read`: a slow open under that lock would
    // block every other `with` caller, including the stop path.
    let (root, native) = match cp.session_file_root(&model_id).and_then(|access| {
        crate::read::session_root(&access.root).map(|root| (root, access.native))
    }) {
        Ok(access) => access,
        Err(err) => {
            // Which failure it was (no such session, or a working directory
            // that no longer exists) goes to the operator's log, as for a
            // read.
            tracing::warn!(
                model_id,
                error = %err,
                "a device asked to preview a file in a session whose directory could not be \
                 resolved"
            );
            refuse_preview(cp, device_id, nonce, "unavailable");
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
            let reason = match refusal {
                crate::preview::PreviewRefusal::NotFound => "not_found",
                crate::preview::PreviewRefusal::NotAFile => "not_a_file",
                crate::preview::PreviewRefusal::TooLarge => "too_large",
                crate::preview::PreviewRefusal::NotPreviewable => "not_previewable",
            };
            refuse_preview(cp, device_id, nonce, reason);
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
        refuse_preview(cp, device_id, nonce, "unavailable");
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
/// connection that asked with `app_ready` or `app_refused`. An open that a
/// newer one superseded gets no answer, because the phone no longer waits
/// for it.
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
    // The registry transaction ends before any filesystem work begins, for
    // the same reason as in `serve_read`.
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
            manifest: Some(opened.from_manifest),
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

/// **From `OsRng`, not the thread RNG.** This is a bearer credential: the
/// plain GET that redeems it identifies no device, so guessing a token means
/// reading a file. The thread generator is seeded once per thread and is not
/// designed to be unpredictable from its own output. Thirty-two bytes, so
/// the token's lifetime is the only practical bound on its use, not the
/// number of guesses that fit in that lifetime.
fn mint_preview_token() -> String {
    let mut raw = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    hex::encode(raw)
}

/// One directory's names, stamped with the session id and the read's token.
/// `read.rs` leaves both blank, because it does not receive the session id or
/// the token.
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

/// A read the *server* refused, in the shape that was asked for.
///
/// Two vocabularies, because the two payloads carry a refusal differently: a
/// listing's `error` is a sentence the phone shows unchanged, and a window's
/// `refused` is a machine word from which the phone builds its own sentence.
/// Sending a sentence where a word belongs would put this server's English
/// text into the reader's refusal line.
fn frame_for_refused_read(
    model_id: &str,
    want: Want,
    requested: &str,
    nonce: Option<&str>,
    word: &str,
    sentence: &str,
) -> Frame {
    match want {
        // A read with no offset, refused before the filesystem could decide
        // its kind, is refused as a listing: that is the shape such a read is
        // answered in, and the phone shows a listing's `error` sentence
        // whatever it asked for next.
        Want::Unresolved | Want::Listing => frame_for_file_listing(
            model_id,
            payload::FileListing {
                model_id: String::new(),
                native: None,
                // The path as requested, since it was never resolved.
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
                // The file was not measured, so no size is claimed. An invented
                // size would make the reader size its scroll rail from a value
                // nobody read.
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

/// The envelope of every read answer.
///
/// `control`, because a device's own answers arrive on that channel, and
/// **`seq: 0`**, which `frame` writes. The phone receives this as a live
/// frame, where gap detection compares control sequences, and any
/// placeholder larger than the channel's actual top would make the app
/// report a gap and then fetch a backlog of thousands of heartbeats to fill
/// it. A sequence would be meaningless anyway: this frame is never stored, so
/// it has no position.
fn read_frame(model_id: &str, kind: &str, body: serde_json::Value) -> Frame {
    frame(
        "control",
        (!model_id.is_empty()).then_some(model_id),
        kind,
        body,
    )
}

/// The answer, or a refusal in its place when the answer is too large to
/// deliver.
///
/// A window's text is already cut to fit (`read.rs` measures the serialized
/// frame with placeholders longer than anything written here), but the *path*
/// a device sends is not bounded anywhere, and a refusal returns it so the
/// caller can see what was refused. On the published path the store replaces
/// an oversized record with its own marker. The direct path has no such step,
/// so a frame over the limit would be dropped with no error sent to the
/// phone. It is measured and replaced here, without the path and with the
/// token: the nonce correlates the answer, and a path too long to deliver
/// cannot be shown either.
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
/// `list_dir` refuses a listing whose path, parent or root is not valid UTF-8
/// before returning. A UTF-8 symlink name can still resolve to a non-UTF-8
/// target, and a name that cannot round-trip unchanged would lead the device
/// to ask for a directory that does not exist. Every path reaching this
/// function has therefore been checked, and the `expect` names that check
/// instead of silently substituting a lossy conversion.
fn on_the_wire(path: &std::path::Path) -> String {
    path.to_str()
        .expect("list_dir refuses a listing whose paths are not valid UTF-8")
        .to_string()
}

/// How many whole records a page of frames carries.
///
/// Not `frames.len()`: a record too large for one frame is read from the store
/// as several frames sharing its sequence. The tail is counted in records,
/// because the phone asks for records and a page boundary must never split
/// one.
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

/// Reads a signed command from the frame that carried it, or records a
/// refusal and returns `None`. Every arm of [`inbound`] that executes a signed
/// command calls it, and so does the app open in [`dispatch`]. Dictation uses
/// the two halves, [`parse_signed_command`] and [`validate_signed_command`],
/// directly.
///
/// **This is the second of two enforcers, and neither is optional.** `tunneld`
/// parses the same payload with the same type at the trust boundary, but the
/// link that carries the frame here is a loopback socket with no
/// authentication of its own. Without this parse, one misconfigured listener
/// would leave the control plane with no strict parse at all.
///
/// `kind` names the arm, and the table gives the word a refusal of it is
/// recorded under, so the two cannot diverge: the parse compares the
/// payload's own action with the word the table gives `kind`, and a wrong
/// pairing would refuse every valid frame of that kind visibly rather than
/// record a refusal under the wrong word.
fn signed_command(
    cp: &Cp,
    device_id: &str,
    frame: &Frame,
    kind: CommandKind,
) -> Option<SignedAction> {
    let Some(command) = kind.spec().refused_as else {
        // Only a session kind has no refusal word, and no arm reads a session
        // kind as a signed command. The command is not executed either way.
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
            // A payload sent under another frame kind still parses as a
            // command, and the asking device matches the refusal by its nonce.
            // A payload that did not parse has no nonce.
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

/// The second enforcer's parse, also used by the dictation path, which stores
/// nothing: the frame's kind must be `kind`, and the payload's own action must
/// be the one the table gives `kind` ([`CommandKind::accepts`]).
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

/// Checks freshness and spends the per-device nonce durably, whatever way the
/// caller answers a refusal. It never publishes a refusal record itself.
///
/// The rule is [`proto::freshness::admit`], the same one `tunneld` applies
/// against its own log, with `kind`'s nonce rule from the table. An empty
/// nonce where the table requires one is refused. Freshness is checked
/// before the spend, so a stale command does not use up the nonce the device
/// will send again. Only `preview` may carry no nonce, which spends nothing,
/// so such a preview is not single-use.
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
    // A signature proves who wrote a command and that it is unchanged, but
    // not when it was written. Without the freshness check a captured payload
    // would keep working for as long as the key stays enrolled, and without
    // the spend it would work more than once inside the freshness window.
    match proto::freshness::admit(
        rule,
        device_id,
        action,
        cp.dispatch.nonces(),
        proto::frame::now_ms(),
    ) {
        Err(RefusalReason::Stale) => {
            if action.issued_at() == proto::freshness::UNSTAMPED {
                // Refused with the same word as a command signed too long ago,
                // because the phone could do nothing different with a separate
                // word. The real cause, a device running an app older than this
                // server, appears only in the operator's server log. The message
                // is fixed text, so this validator can also check dictation
                // input without writing any of that input to the log.
                tracing::warn!(
                    "a signed command carried no issued_at and was refused as stale; the device is running an app that predates the field"
                );
            }
            Err(RefusalReason::Stale)
        }
        Err(because) => Err(because),
        // Not a refusal: the command stays single-use while this daemon runs,
        // and refusing the operator's stop because a file could not be written
        // would be the worse failure. Only the protection across a restart is
        // lost, and the log says so.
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

/// **The check never runs on the reader or on a worker slot.** It starts two
/// harnesses and can wait up to [`crate::usage::DEADLINE_MS`] for them, and a
/// slot held that long is unavailable to a stop. There is therefore at most
/// one usage thread: a device that asks while it runs is added to the waiters
/// and answered when it finishes, and a repeated request from the same device
/// is answered once. No thread, slot or process is used per request, so a
/// phone opening Settings repeatedly accumulates nothing.
fn ask_usage(cp: &Arc<Cp>, device_id: String) {
    let start = {
        let mut waiters = cp.usage.usage_waiters();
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

/// A device that asked while a check was running gets that check's reading,
/// which is at most the deadline old. The loop then calls
/// [`crate::usage::check_all`] again for devices that arrived meanwhile, and
/// the cache answers without starting anything. Each answer goes to its own
/// device as a [`CpToTun::Direct`] and is never stored, because it is an
/// account's state at one moment, not an event in a resident's history.
fn answer_usage(cp: &Cp) {
    // A panic below would otherwise leave the check marked as running, and
    // every later request would join a check that never answers. The devices
    // already waiting stay listed, so the next check answers them.
    let _release = super::usage_state::OnPanic(|| cp.usage.usage_waiters().running = false);
    #[cfg(feature = "testing")]
    if cp.test_hooks.take_usage_panic() {
        panic!("a usage check panicked, because a test asked it to");
    }
    loop {
        let cfg = cp.usage.probe_config();
        let limits = crate::usage::check_all(&cfg, || cp.usage_now());
        let devices = {
            let mut waiters = cp.usage.usage_waiters();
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

/// The strict parse: the command, or the class of malformation to record.
///
/// The payload is accepted under `kind` only when its own action is the word
/// the table gives `kind` ([`CommandKind::accepts`]). That word equals the
/// kind's own name for every row except `CommandKind::DeployResponse`, whose
/// payload signs `deploy`. The table row records this, so the check is also
/// correct for that kind, although the table routes it to the updater and it
/// never reaches an arm here.
fn read_command(
    body: &serde_json::Value,
    kind: CommandKind,
) -> Result<SignedAction, RefusalReason> {
    match SignedAction::from_signed_body(body) {
        Ok(action) if kind.accepts(&action) => Ok(action),
        // Signed for one action and delivered under another. The frame's kind
        // is outside the signature, so the envelope claims an action the
        // operator did not authorise. This check is required and must stay
        // whatever else changes here.
        Ok(_) => Err(RefusalReason::UnknownAction),
        // The class of malformation comes from the error itself and is
        // deliberately not derived again here: the trust boundary refuses the
        // same payloads and must report them with the same words, or the
        // operator would read two different accounts of one frame depending on
        // which enforcer refused it first.
        Err(err) => Err(err.reason()),
    }
}

/// Records a refusal in the trace of the session the frame named, so it
/// appears in the operator's view of that conversation.
///
/// The id is taken from the unsigned frame envelope. That is safe here,
/// unlike for a command's target, because it decides only which conversation
/// the record goes into, never what is done to one, and `note_refusal` looks
/// it up in the registry rather than trusting it. An id the registry does not
/// hold writes nothing.
fn note_refusal(
    cp: &Cp,
    model_id: Option<&str>,
    command: RefusedCommand,
    because: RefusalReason,
    nonce: Option<&str>,
) {
    match cp.note_refusal_carrying(model_id, command, because, nonce) {
        RefusalOutcome::Recorded => {}
        // `note_refusal_carrying` has already logged each of these, and none
        // can be acted on here: a refusal naming no session, or one the
        // registry does not hold, has no trace to write into. Matched
        // explicitly rather than with a wildcard, so a new outcome cannot be
        // added without deciding how to handle it here.
        RefusalOutcome::NoSession | RefusalOutcome::NoSuchSession | RefusalOutcome::NotRecorded => {
        }
    }
}

/// Two types rather than one: the modes a device may request, and the meaning
/// of an absent or unreadable field, belong to the wire type and are decided
/// before this conversion.
fn stop_mode(mode: proto::action::StopMode) -> StopMode {
    match mode {
        proto::action::StopMode::Interrupt => StopMode::Interrupt,
        proto::action::StopMode::Stop => StopMode::Stop,
    }
}

/// The payload shared by the `stop`, `resume` and `forget` acks. There are
/// three frame builders rather than one with a kind argument, because readers
/// match on the kind and each builder has its own callers.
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

/// `delivered` and `reason` report *delivery* and nothing else. When text and
/// nonce parsed but later validation refuses the request, a `false` ack
/// completes the correlated send while the refusal record in the trace carries
/// the parser's reason. A body without a usable nonce cannot be correlated and
/// gets only its refusal record.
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
        // Written as an explicit null when there is no reason. The app reads
        // it only on a failure, so the null is never shown, but the field is
        // part of the shape both sides are written against.
        reason: reason.map(str::to_string),
    };
    frame("control", Some(model_id), payload::CHAT_ACK, ack.to_body())
}

/// `detail` is the harness's own sentence when it gives one. Claude Code
/// 2.1.251 refuses a compaction with "Not enough messages to compact.", which
/// is more informative than any word this side could substitute.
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

/// `detail` comes from the component that determined the reason and is never
/// composed here. On a `Refused` it is this control plane's own sentence,
/// which distinguishes a model the resident does not offer from a resident
/// that reported no list. On a `Failed` from a harness it is the harness's
/// text, passed on for the same reason as a compact's: it is more informative
/// than any word this side could substitute.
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

/// A successful launch carries the new id, a refusal carries the reason to
/// display. Neither writes the other's field as null: the app distinguishes
/// them by `result`, and a reason beside `started` would have no place on
/// screen.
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

pub(crate) fn frame_for_resume_ack(model_id: &str, nonce: &str, result: &str) -> Frame {
    frame(
        "control",
        Some(model_id),
        payload::RESUME_ACK,
        command_ack(model_id, nonce, result).to_body(),
    )
}

/// Carries the model id, which after a successful removal can no longer be
/// looked up.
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

pub(crate) const SESSION_DIRECTORY_UNREADABLE: &str = "that session's directory could not be read";

/// A busy refusal of a browse, in the normal listing-error shape including the
/// token, because a refusal that cannot be matched to the tap that caused it
/// would be shown against whatever folder is on screen.
pub(crate) fn frame_for_busy_listing(requested: &str, nonce: Option<&str>) -> Frame {
    frame(
        "control",
        None,
        payload::LISTING,
        refused_listing(
            requested,
            "the server is too busy to read a directory right now",
            payload::browse_refusal::BUSY,
            nonce,
        )
        .to_body(),
    )
}

/// A listing that answers a browse without having read anything.
///
/// `root` and `here_sessions` are omitted rather than zeroed. A breadcrumb
/// trail drawn from an invented root would point somewhere the operator cannot
/// open, and a reply that never read the directory cannot claim it holds no
/// residents. `path` is the path as requested, since it was never resolved.
fn refused_listing(
    requested: &str,
    error: &str,
    reason: &str,
    nonce: Option<&str>,
) -> payload::Listing {
    payload::Listing {
        path: requested.to_string(),
        parent: None,
        root: None,
        here_sessions: None,
        entries: Vec::new(),
        error: Some(error.to_string()),
        reason: Some(reason.to_string()),
        nonce: nonce.map(str::to_string),
    }
}

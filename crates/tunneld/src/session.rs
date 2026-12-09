use crate::hub::Hub;
use crate::registry::Device;
use proto::action::SignedAction;
use proto::command::{Auth, CommandKind};
use proto::freshness::{Admitted, Persistence};
use proto::identity::verify_body;
use proto::link::{RefusalReason, RefusedCommand, TunToCp};
use proto::payload::{NotifyState, ServerPayload as _};
use proto::replay::Replay;
use proto::wire::{ClientMsg, ServerMsg};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Every device subscribes to control for activity, heartbeats and
/// published acknowledgements. File answers and other direct replies
/// use the same channel without a log position.
const CONTROL: &str = "control";

/// The kind word is shared with the control-plane publisher. A divergent local
/// literal would silently prevent the phone from receiving its session list.
const ACTIVITY_MAP: &str = proto::payload::MODELS;

const NOTIFY_STATE: &str = proto::payload::NOTIFY_STATE;

#[derive(Debug)]
pub enum Effect {
    /// Carry the original signed frame over the separate dictation link so
    /// the control plane can reverify it and spend its own durable nonce log.
    DictateBegin {
        device_id: String,
        begin: proto::action::DictateBegin,
        frame: proto::frame::Frame,
    },
    ToClient(ServerMsg),
    ToCp(TunToCp),
    /// Dropped, not queued behind controls, when the control-plane queue is full.
    ToCpDroppable(TunToCp),
    /// The `rid` stays in this daemon, on the answer route, and never
    /// reaches the control plane.
    RangeToCp {
        msg: TunToCp,
        rid: Option<u64>,
    },
    SetPush {
        device_id: String,
        subscription: String,
    },
    SetNotify {
        device_id: String,
        model_id: String,
        on: bool,
    },
    /// Forward verified deploy or root commands over `card.sock` through
    /// `App::updater_tx`. If no updater is configured, `cardlink` directly
    /// refuses responses. A configured but disconnected updater queues them
    /// until connection, as described in that module.
    ToUpdater(proto::update::TunToUpdater),
    DeployDecline {
        request_id: String,
        nonce: String,
    },
    /// Read the device registry in this daemon, which owns it. The asking
    /// device id marks the row that must not offer self-revocation.
    ListDevices {
        device_id: String,
    },
    /// The device id comes from the session, never the unsigned body, so a
    /// phone cannot rename another device.
    Rename {
        device_id: String,
        name: String,
    },
    /// Requester and target are separate: the session identifies the requester,
    /// and the signed payload identifies the target. The revoke operation later
    /// refuses self-revocation. Requiring equality here would refuse real
    /// revokes, while trusting the outer target would allow a signed approval
    /// to be redirected to another device.
    ///
    /// Preserve the exact payload string and signature for the root helper
    /// to verify independently against the registry. Re-encoding parsed
    /// values would change the signed bytes and invalidate the signature.
    Revoke {
        requester: String,
        target: String,
        nonce: String,
        payload: String,
        sig: String,
    },
}

/// Send authoritative per-device opt-ins on subscription rather than
/// rendering potentially stale choices from local app storage.
///
/// Use sequence zero because this synthesized answer has no channel-log
/// position. Claiming one could hide a real frame below the app's
/// high-water mark. Preserve `BTreeSet` order through [`NotifyState`]
/// so identical sets do not cause unnecessary interface redraws.
/// Use the shared body type rather than a separate JSON shape.
pub fn notify_state_frame(models: &BTreeSet<String>) -> proto::frame::Frame {
    let body = NotifyState {
        models: models.iter().cloned().collect(),
    };
    proto::frame::Frame::unsequenced(CONTROL, NOTIFY_STATE, None, Some(body.to_body()))
}

// Read authentication, action words, refusal vocabulary and routing from
// the shared `CommandKind` table. Exhaustive matches require every new
// variant to have both a table row and a handler.

// Bound correlation tokens before forwarding because the control plane
// measures serialized response size before stamping the echoed nonce.
// A nonce wider than that measurement's placeholder could push a valid
// file window over `MAX_FRAME_BYTES`, dropping the reply. For example,
// a 40 KiB nonce can make a 24 KiB window exceed the limit.
//
// Refuse rather than trim: changing a nonce prevents the phone from
// matching the answer to its pending request. The boundary limits width
// without interpreting the token's contents.
//
// The shared `MAX_NONCE_BYTES` must equal `MAX_MODEL_ID_LEN`, since
// `read::MAX_STAMPED_BYTES` uses one placeholder width for all stamped
// fields. Assert equality at build time instead of maintaining duplicate
// limits by convention.
//
// Escaping consumes delivery headroom: 128 nonce bytes can expand to
// 768 JSON bytes, 640 beyond the placeholder, within the 1024 bytes
// reserved between `MAX_DELIVER_BYTES` and `MAX_FRAME_BYTES`. Valid
// resident ids contain no JSON-escaped characters.
const _: () = assert!(proto::payload::MAX_NONCE_BYTES == crate::registry::MAX_MODEL_ID_LEN);

pub struct SessionState {
    device: Device,
    subscribed: HashSet<String>,
    // Track delivered sequences and parts across replay and live broadcast
    // to suppress a frame arriving on both paths during subscription.
    // Split records share a sequence, so the high-water mark alone cannot
    // identify duplicates. Clear the part set when the sequence advances:
    // a channel emits all parts before beginning the next record.
    sent_hwm: HashMap<String, (u64, HashSet<u32>)>,
    /// The spent-nonce log is shared across this daemon's connections. A
    /// per-session set would allow captured payloads to replay on another
    /// connection.
    nonces: std::sync::Arc<proto::freshness::NonceLog>,
    /// Identify the opening connection to the control plane. Several
    /// connections for one device can have different pending app opens.
    conn: u64,
    /// Pass the tunnel origin with app opens so the control plane can
    /// construct the app origin.
    tunel_origin: String,
}

impl SessionState {
    pub fn new(device: Device, nonces: std::sync::Arc<proto::freshness::NonceLog>) -> Self {
        Self {
            device,
            subscribed: HashSet::new(),
            sent_hwm: HashMap::new(),
            nonces,
            conn: 0,
            tunel_origin: String::new(),
        }
    }

    /// Connection handlers supply both values. Sessions constructed without
    /// them, including most tests, retain id zero and an empty origin.
    pub fn for_connection(mut self, conn: u64, tunel_origin: String) -> Self {
        self.conn = conn;
        self.tunel_origin = tunel_origin;
        self
    }

    pub fn wants(&self, channel: &str) -> bool {
        self.subscribed.contains(channel)
    }

    /// The function applies the same delivered-record bookkeeping to live and
    /// replayed frames so the two paths agree on duplicate suppression.
    fn mark_delivered(entry: &mut (u64, HashSet<u32>), seq: u64, part: Option<u32>) {
        let (hwm, parts) = entry;
        if seq > *hwm {
            *hwm = seq;
            parts.clear();
        }
        if seq == *hwm {
            if let Some(part) = part {
                parts.insert(part);
            }
        }
    }

    pub fn on_live(&mut self, frame: &proto::frame::Frame) -> bool {
        if !self.wants(&frame.channel) {
            return false;
        }
        let entry = self
            .sent_hwm
            .entry(frame.channel.clone())
            .or_insert_with(|| (0, HashSet::new()));
        let deliver = frame.seq > entry.0
            || (frame.seq == entry.0 && frame.part.is_some_and(|p| !entry.1.contains(&p)));
        if deliver {
            Self::mark_delivered(entry, frame.seq, frame.part);
        }
        deliver
    }

    pub fn handle(&mut self, hub: &mut Hub, msg: ClientMsg) -> Vec<Effect> {
        match msg {
            ClientMsg::Subscribe {
                channel,
                after_seq,
                tail,
            } => {
                self.subscribed.insert(channel.clone());
                let mut out = Vec::new();
                // Read requested tails from the durable store. After a daemon restart,
                // a missing in-memory channel replays as complete and empty, hiding
                // an existing conversation without a `replay_gap`.
                //
                // Keep cursor-based reconnects and control subscriptions on the ring.
                // Control heartbeats are frequent and must not require disk history.
                //
                // Do not mark a store tail delivered here: it returns over the direct
                // channel without passing through this session. An invented high-water
                // mark could suppress live frames this session has never sent. A frame
                // published between subscription and the store read may arrive twice,
                // and the app deduplicates those copies by sequence.
                let mut frames = if tail > 0 {
                    out.push(Effect::ToCp(TunToCp::TailRequest {
                        device_id: self.device.device_id.clone(),
                        channel: channel.clone(),
                        after_seq,
                        tail,
                        // Stamp through `AnswerRoutes::stamp` before forwarding so the
                        // answer returns to this connection.
                        ask: 0,
                    }));
                    Vec::new()
                } else {
                    match hub.replay(&channel, after_seq, tail) {
                        Replay::Complete(frames) => frames,
                        Replay::Truncated {
                            available,
                            missing_from,
                            missing_to,
                        } => {
                            out.push(Effect::ToClient(ServerMsg::ReplayGap {
                                channel: channel.clone(),
                                missing_from,
                                missing_to,
                            }));
                            available
                        }
                    }
                };
                // Filter replayed root frames to the newest request so reconnecting
                // devices do not redraw completed older commands.
                if channel == proto::update::UPDATE {
                    frames = crate::cardlink::newest_root_request_only(frames);
                }
                // Send the latest map to a new subscriber unless replay already
                // contains it. Maps publish only on change, so subscribing from the
                // stream end during a quiet period otherwise supplies no resident list.
                // Avoid republishing unchanged maps, which would redraw active views.
                if channel == CONTROL {
                    // Retain and send all pieces so the app can reassemble a split map.
                    let map = hub.latest_map(&channel);
                    if let Some(seq) = map.first().map(|f| f.seq) {
                        if !frames.iter().any(|f| f.seq == seq) {
                            // Prepend the earlier map to preserve sequence order in the replay.
                            frames.splice(0..0, map);
                        }
                    }
                    // Send this device's opt-ins too. They are state absent from the
                    // shared channel log.
                    out.push(Effect::ToClient(ServerMsg::Frame {
                        frame: notify_state_frame(&self.device.notify_models),
                    }));
                }
                if !frames.is_empty() {
                    let entry = self
                        .sent_hwm
                        .entry(channel.clone())
                        .or_insert_with(|| (0, HashSet::new()));
                    for f in &frames {
                        Self::mark_delivered(entry, f.seq, f.part);
                    }
                }
                out.extend(
                    frames
                        .into_iter()
                        .map(|frame| Effect::ToClient(ServerMsg::Frame { frame })),
                );
                out
            }
            ClientMsg::SendFrame { frame } if frame.v > proto::frame::PROTO_V => {
                vec![Effect::ToClient(ServerMsg::Error {
                    message: format!("unsupported protocol version {}", frame.v),
                })]
            }
            ClientMsg::SendFrame { frame } => match CommandKind::from_wire(&frame.kind) {
                // Require signatures for process starts with write authority (`launch`,
                // `resume`, `open_app`), irreversible trace deletion (`forget`), and
                // context loss (`compact`). Stops preserve resumable context, while
                // compaction discards conversation detail.
                //
                // The durable `set_harness_model` choice changes the configured spending
                // rate for future turns, unlike unsigned chat at the existing rate.
                // Revocation removes another device's enrolment and peer, requiring
                // desk pairing to restore access. Its target must be signed to prevent
                // redirecting approval to another device.
                //
                // Usage and launch-model queries also start harnesses under operator
                // credentials, despite writing no user files. Signing prevents a
                // captured command from authorizing repeated harness starts.
                // Authentication membership comes from the command table. Other
                // command-specific reasons are stated on their routing arms.
                Some(kind) if matches!(kind.spec().auth, Auth::Signed { .. }) => {
                    let spec = kind.spec();
                    let Auth::Signed { nonce: rule, .. } = spec.auth else {
                        // The enclosing guard admits only signed kinds.
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })];
                    };
                    // Retain the verified parsed value for updater commands. Control-plane
                    // commands instead forward the entire signed frame for independent
                    // verification and parsing.
                    let signed = frame.body.as_ref().and_then(|b| {
                        verify_body(&self.device.sign_pub, b).map(|payload| (b, payload))
                    });
                    let Some((body, payload)) = signed else {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("invalid signature on {} frame", frame.kind),
                        })];
                    };
                    // Parse signed bytes with the shared action type rather than default
                    // missing fields downstream, especially the resident being targeted.
                    // Reject malformed payloads here and send a refusal message to the
                    // control plane for trace recording. This daemon cannot write that
                    // trace or acquire the control-plane registry lock.
                    //
                    // Attribute refusals to the session's device id. Reading identity from
                    // the frame would let one enrolled phone impersonate another in the trace.
                    let device_id = self.device.device_id.clone();
                    let Some(command) = spec.refused_as else {
                        // Table tests require a refusal word for every signed kind. Still
                        // return an error rather than panic or attribute a refusal to an
                        // unrelated command if that invariant is violated.
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })];
                    };
                    // Use the outer model id only for refusal-record placement, never for
                    // command targeting: the signature does not cover it. Validate its
                    // shape here and resolve it against the registry in the control plane.
                    // An invalid id must not create a new session.
                    let on_session = frame
                        .model_id
                        .as_deref()
                        .filter(|id| crate::registry::valid_model_id(id))
                        .map(str::to_string);
                    // Echo a nonce only after the verified payload parses, so a refusal
                    // can correlate with that command. Malformed payloads carry none.
                    let refused = move |reason, action: Option<&SignedAction>| {
                        vec![Effect::ToCp(TunToCp::Refused {
                            device_id,
                            command,
                            reason,
                            model_id: on_session,
                            nonce: action.and_then(|a| proto::link::carried_nonce(a.nonce())),
                        })]
                    };
                    // Use the shared parse error's reason so both enforcers classify the
                    // same malformed payload consistently.
                    let action = match SignedAction::from_signed_body(body) {
                        Ok(action) => action,
                        Err(err) => return refused(err.reason(), None),
                    };
                    // Require the frame kind to match the signed action before freshness
                    // and nonce spending, so a re-kinded payload consumes no nonce.
                    // Action words are injective. Only `deploy_response` deliberately uses
                    // a different signed word, `deploy`.
                    if !kind.accepts(&action) {
                        return refused(RefusalReason::UnknownAction, Some(&action));
                    }
                    // Check freshness before spending the nonce, so stale commands consume
                    // nothing. Then spend per device across command kinds to prevent replay
                    // within the freshness window. A signature alone establishes neither
                    // recency nor single use.
                    //
                    // Preview alone permits an absent nonce under `Optional`. Spend nothing
                    // in that case rather than treating the second nonce-less preview as a
                    // replay of the first. Such previews are intentionally replayable within
                    // the freshness window, minting new capabilities for files the device
                    // can already read. When supplied, a nonce also correlates the reply.
                    match proto::freshness::admit(
                        rule,
                        &self.device.device_id,
                        &action,
                        &self.nonces,
                        proto::frame::now_ms(),
                    ) {
                        Err(reason) => {
                            if reason == RefusalReason::Stale
                                && action.issued_at() == proto::freshness::UNSTAMPED
                            {
                                // Reuse the phone's `stale` outcome for a missing timestamp. Log the
                                // missing stamp with device and kind because the wire reason cannot
                                // distinguish it from an expired timestamp. A missing stamp can
                                // indicate an app that predates the `issued_at` field.
                                tracing::warn!(
                                    device = %self.device.device_id,
                                    kind = %frame.kind,
                                    "a signed command carried no issued_at and was refused as stale; the device is running an app that predates the field"
                                );
                            }
                            return refused(reason, Some(&action));
                        }
                        // Admit despite persistence failure so an unwritable log does not
                        // prevent a stop. Replay remains blocked in memory until restart.
                        // Log the loss of durable protection.
                        Ok(Admitted::Spent(Persistence::InMemoryOnly(why))) => {
                            tracing::warn!(
                                device = %self.device.device_id,
                                error = %why,
                                "the nonce log could not be written; a replay is refused only until this daemon restarts"
                            );
                        }
                        Ok(Admitted::Spent(Persistence::Durable) | Admitted::NothingSpent) => {}
                    }
                    // Keep routing exhaustive and checked against the table. The preceding
                    // `accepts` call binds the action variant to its kind. Still return
                    // refusals for impossible mismatches rather than expose a panic.
                    match kind {
                        // Use a separate transport for bounded audio and local inference so
                        // audio cannot delay Stop. Forward the signed begin frame for the
                        // control plane's own verification and nonce spending.
                        CommandKind::DictateBegin => match action {
                            SignedAction::DictateBegin(begin) => vec![Effect::DictateBegin {
                                device_id: self.device.device_id.clone(),
                                begin,
                                frame,
                            }],
                            other => refused(RefusalReason::UnknownAction, Some(&other)),
                        },
                        // The updater owns deploy and enrolment operations, not resident
                        // lifecycle or traces. Forward the verified payload value unchanged
                        // for its independent checks, including the inner deploy signature
                        // this boundary does not verify.
                        CommandKind::DeployResponse => {
                            vec![Effect::ToUpdater(proto::update::TunToUpdater::Response {
                                device_id: self.device.device_id.clone(),
                                payload,
                            })]
                        }
                        // Route root decisions to the updater, which verifies the deploy key's
                        // inner signature. Require a nonempty `root_sig` for approval here,
                        // returning `Malformed` when absent. Declines need no inner signature.
                        CommandKind::RootResponse => match action {
                            SignedAction::RootResponse(ref response)
                                if response.decision == proto::action::RootDecision::Approve
                                    && response.root_sig.as_deref().is_none_or(str::is_empty) =>
                            {
                                refused(RefusalReason::Malformed, None)
                            }
                            SignedAction::RootResponse(_) => vec![Effect::ToUpdater(
                                proto::update::TunToUpdater::RootResponse {
                                    device_id: self.device.device_id.clone(),
                                    payload,
                                },
                            )],
                            other => refused(RefusalReason::UnknownAction, Some(&other)),
                        },
                        // Echo the enrolment nonce through the updater to correlate its
                        // unstored, sequence-zero fingerprint reply on the phone.
                        CommandKind::DeployEnroll => match action {
                            SignedAction::DeployEnroll(enroll) => {
                                vec![Effect::ToUpdater(proto::update::TunToUpdater::Enroll {
                                    device_id: self.device.device_id.clone(),
                                    deploy_pub: enroll.deploy_pub,
                                    nonce: enroll.nonce,
                                })]
                            }
                            other => refused(RefusalReason::UnknownAction, Some(&other)),
                        },
                        // This daemon owns the device registry and can contact the root
                        // WireGuard helper. The control plane cannot revoke devices.
                        //
                        // Take the requester from the session and the target from the signed
                        // payload. They may differ. The operation's self-revocation policy is
                        // enforced later by `revoke::run`, not by frame-shape validation here.
                        CommandKind::RevokeDevice => match action {
                            SignedAction::RevokeDevice(revoke) => {
                                // Preserve verified payload bytes and signature for helper verification.
                                // Return a malformed refusal rather than panic if either is missing.
                                let (Some(payload_str), Some(sig)) = (
                                    body.get("payload").and_then(|p| p.as_str()),
                                    body.get("sig").and_then(|s| s.as_str()),
                                ) else {
                                    return refused(RefusalReason::Malformed, None);
                                };
                                vec![Effect::Revoke {
                                    requester: self.device.device_id.clone(),
                                    target: revoke.device_id,
                                    nonce: revoke.nonce,
                                    payload: payload_str.to_string(),
                                    sig: sig.to_string(),
                                }]
                            }
                            other => refused(RefusalReason::UnknownAction, Some(&other)),
                        },
                        // An app process may write its folder. Route its answer to the
                        // connection that opened it, distinguishing Safari and the installed
                        // app on one phone. Forward the signed frame whole for the control
                        // plane to verify and spend its own nonce log.
                        CommandKind::OpenApp => vec![Effect::ToCp(TunToCp::OpenApp {
                            device_id: self.device.device_id.clone(),
                            conn: self.conn,
                            frame,
                            tunel_origin: self.tunel_origin.clone(),
                        })],
                        // Forward whole for independent verification, parsing and nonce spending.
                        CommandKind::Stop
                        | CommandKind::ApprovalResponse
                        | CommandKind::Launch
                        | CommandKind::Resume
                        | CommandKind::Forget
                        // Batch deletion carries the same destructive authority as deleting
                        // a single resident and its trace.
                        | CommandKind::ForgetMany
                        // Bind cancellation to the native task's identity and generation.
                        | CommandKind::CancelNative
                        | CommandKind::Preview
                        | CommandKind::Compact
                        | CommandKind::SetHarnessModel
                        // Usage queries start harnesses, so they require signed authority.
                        | CommandKind::UsageLimits
                        // The Codex model-list query starts a harness process.
                        | CommandKind::LaunchModels
                        // A save changes a file the operator owns.
                        | CommandKind::WriteFile => vec![Effect::ToCp(TunToCp::Inbound {
                            device_id: self.device.device_id.clone(),
                            frame,
                        })],
                        // The signed guard excludes these session-authenticated kinds.
                        CommandKind::Chat
                        | CommandKind::Browse
                        | CommandKind::Read
                        | CommandKind::FoundTranscript
                        | CommandKind::ResolvePaths
                        | CommandKind::FinishedChildren
                        | CommandKind::CloseApp
                        | CommandKind::ListDevices
                        | CommandKind::RenameDevice
                        | CommandKind::Notify
                        | CommandKind::DeployCommit
                        | CommandKind::DeployDecline
                        | CommandKind::Diagnostics => vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })],
                    }
                }
                // Authenticate these commands through the Noise session and enrolment.
                // File reads and path resolution create no process, delete no trace
                // and mint no bearer capability. Replies remain on the authenticated
                // session, unlike preview URLs.
                //
                // Forward paths unexamined to the control plane's single containment
                // interpreter. This boundary has no root against which to resolve them.
                // Take the destination device from the session so a sender cannot
                // direct file contents to another phone.
                //
                // Bound echoed nonce width using the table's `bounds_nonce_width` and
                // the response-size invariant above `SessionState`. Do not interpret
                // its contents. A non-string nonce cannot be echoed and is rejected
                // by the typed control-plane reader.
                //
                // Found transcript pages are reads too and use the same nonce budget.
                // Found ids can contain `/` and are interpreted by the control plane.
                // Signed targets are also left to that plane, which rejects ids without
                // the required registered resident or native binding. Resolve-path
                // answers use the resident's file root and the same nonce-width bound.
                Some(
                    kind @ (CommandKind::Chat
                    | CommandKind::Browse
                    | CommandKind::Read
                    | CommandKind::FoundTranscript
                    | CommandKind::ResolvePaths
                    | CommandKind::FinishedChildren),
                ) => {
                    let nonce_too_wide = kind.spec().bounds_nonce_width()
                        && frame
                        .body
                        .as_ref()
                        .and_then(|b| b.get("nonce"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|n| n.len() > proto::payload::MAX_NONCE_BYTES);
                    if nonce_too_wide {
                        // Return a client error without a trace refusal: `RefusedCommand` has
                        // no read variant and the closed reason set has no width reason.
                        // Inventing a word would produce an outcome the phone cannot display.
                        // `WrongType` is inapplicable to a correctly typed but oversized string.
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!(
                                "a {}'s nonce may be at most {} bytes",
                                frame.kind,
                                proto::payload::MAX_NONCE_BYTES
                            ),
                        })];
                    }
                    vec![Effect::ToCp(TunToCp::Inbound {
                        device_id: self.device.device_id.clone(),
                        frame,
                    })]
                }
                // Take the device from the session, never the body: a piece cannot name one.
                Some(CommandKind::Diagnostics) => vec![Effect::ToCpDroppable(TunToCp::Inbound {
                    device_id: self.device.device_id.clone(),
                    frame,
                })],
                // Closing only stops an app this device opened, creating no process.
                // The screen id prevents a late close stopping a newer screen's app.
                // Take device and connection ids from the session, never the body.
                Some(CommandKind::CloseApp) => {
                    let valid = frame
                        .body
                        .as_ref()
                        .is_some_and(|b| proto::payload::CloseApp::from_body(b).is_ok());
                    if !valid {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: "a close_app must name a model_id, a path and a screen".into(),
                        })];
                    }
                    vec![Effect::ToCp(TunToCp::CloseApp {
                        device_id: self.device.device_id.clone(),
                        conn: self.conn,
                        frame,
                    })]
                }
                // List devices under session authentication because this is a read
                // with no process start, deletion or credential minting. Ignore the
                // body and address the reply to the session device so it cannot be
                // redirected to another phone. Revocation requires separate signed
                // authority.
                Some(CommandKind::ListDevices) => vec![Effect::ListDevices {
                    device_id: self.device.device_id.clone(),
                }],
                // Renaming grants no authority. Read the target from the session,
                // never a body device id. The registry trims and bounds the name.
                Some(CommandKind::RenameDevice) => {
                    let body = frame.body.clone().unwrap_or(serde_json::Value::Null);
                    match proto::payload::RenameDevice::from_body(&body) {
                        Ok(rename) => vec![Effect::Rename {
                            device_id: self.device.device_id.clone(),
                            name: rename.name,
                        }],
                        Err(_) => vec![Effect::ToClient(ServerMsg::Error {
                            message: "rename_device needs a name".into(),
                        })],
                    }
                }
                // Session authentication suffices for changing this device's own
                // notification preferences. Take its id only from the session: using
                // a body-supplied id would allow an unsigned command to rewrite
                // another device's alerts.
                Some(CommandKind::Notify) => {
                    let body = frame.body.clone().unwrap_or(serde_json::Value::Null);
                    let model_id = body.get("model_id").and_then(|m| m.as_str()).unwrap_or("");
                    if !crate::registry::valid_model_id(model_id) {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: "notify needs a well-formed model_id".into(),
                        })];
                    }
                    // Require a boolean: defaulting a missing or mistyped value to false
                    // would silently persist disabled alerts. Distinguish missing and
                    // wrong-type refusals for trace diagnostics.
                    //
                    // Allow unknown unsigned fields for additive protocol changes. Signed
                    // payloads instead reject them because ignoring a signer's field can
                    // change the meaning of the authorized command.
                    let refuse = |reason, message: &str| {
                        vec![
                            Effect::ToCp(TunToCp::Refused {
                                device_id: self.device.device_id.clone(),
                                command: RefusedCommand::Notify,
                                reason,
                                model_id: Some(model_id.to_string()),
                                nonce: None,
                            }),
                            // Return an error as well as recording the refusal, or the alert
                            // control would remain unchanged without any explanation.
                            Effect::ToClient(ServerMsg::Error {
                                message: message.into(),
                            }),
                        ]
                    };
                    let on = match body.get("on") {
                        None => {
                            return refuse(
                                RefusalReason::MissingField,
                                "a notify must say whether alerts are on",
                            )
                        }
                        Some(v) => match v.as_bool() {
                            Some(b) => b,
                            None => {
                                return refuse(
                                    RefusalReason::WrongType,
                                    "a notify's `on` must be true or false",
                                )
                            }
                        },
                    };
                    // Reject ids absent from a readable activity map to avoid retaining
                    // notification keys for nonexistent residents. Shape checks alone
                    // permit unlimited invented ids.
                    //
                    // If no map is readable, including during split-map delivery, allow
                    // the command: a launch may precede the first map containing its id.
                    // The registry's `MAX_NOTIFY_MODELS` remains the unconditional bound.
                    let known: Option<bool> = hub
                        .latest(CONTROL, ACTIVITY_MAP)
                        .and_then(|f| proto::payload::Activity::from_frame(&f).ok())
                        .map(|a| a.models.iter().any(|row| row.id == model_id));
                    if known == Some(false) {
                        return refuse(
                            RefusalReason::UnknownModel,
                            "no session by that name is running",
                        );
                    }
                    {
                        // Update connection-local state so resubscription reflects the new
                        // choice. The registry remains authoritative, and the post-write echo
                        // reports its stored set.
                        if on {
                            self.device.notify_models.insert(model_id.to_string());
                        } else {
                            self.device.notify_models.remove(model_id);
                        }
                        vec![Effect::SetNotify {
                            device_id: self.device.device_id.clone(),
                            model_id: model_id.to_string(),
                            on,
                        }]
                    }
                }
                // Accept automatic watchdog confirmation from any enrolled session.
                // The updater requires its pending request id before the deadline, so
                // replay can confirm only an install it is already awaiting. This
                // command requires no further user action after deploy approval.
                //
                // Take the confirming device from the session for accurate attribution.
                // Read only the request id from the body.
                Some(CommandKind::DeployCommit) => {
                    let request_id = frame
                        .body
                        .as_ref()
                        .and_then(|b| b.get("request_id"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|r| !r.is_empty());
                    let Some(request_id) = request_id else {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: "a deploy_commit must name a request_id".into(),
                        })];
                    };
                    vec![Effect::ToUpdater(proto::update::TunToUpdater::Commit {
                        device_id: self.device.device_id.clone(),
                        request_id: request_id.to_string(),
                    })]
                }
                Some(CommandKind::DeployDecline) => {
                    let body = frame.body.as_ref();
                    let request_id = body.and_then(|b| b.get("request_id")).and_then(serde_json::Value::as_str);
                    let nonce = body.and_then(|b| b.get("nonce")).and_then(serde_json::Value::as_str);
                    match (request_id, nonce) {
                        (Some(id), Some(nonce)) if !id.is_empty() && id.len() <= proto::payload::MAX_NONCE_BYTES
                            && !nonce.is_empty() && nonce.len() <= proto::payload::MAX_NONCE_BYTES => {
                            vec![Effect::DeployDecline { request_id: id.to_owned(), nonce: nonce.to_owned() }]
                        }
                        _ => vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })],
                    }
                }
                // List signed variants explicitly so adding a kind requires an arm.
                // The table-based guard dispatches them before this fallback.
                Some(
                    CommandKind::DictateBegin
                    | CommandKind::Stop
                    | CommandKind::ApprovalResponse
                    | CommandKind::Launch
                    | CommandKind::Resume
                    | CommandKind::Forget
                    | CommandKind::ForgetMany
                    | CommandKind::CancelNative
                    | CommandKind::DeployResponse
                    | CommandKind::DeployEnroll
                    | CommandKind::Preview
                    | CommandKind::Compact
                    | CommandKind::SetHarnessModel
                    | CommandKind::RevokeDevice
                    | CommandKind::UsageLimits
                    | CommandKind::LaunchModels
                    | CommandKind::OpenApp
                    | CommandKind::RootResponse
                    | CommandKind::WriteFile,
                )
                // Unknown kinds have no command-table row.
                | None => vec![Effect::ToClient(ServerMsg::Error {
                    message: format!("clients may not send '{}' frames", frame.kind),
                })],
            },
            ClientMsg::RangeRequest {
                channel,
                from_seq,
                to_seq,
                from_part,
                rid,
            } => {
                vec![Effect::RangeToCp {
                    msg: TunToCp::RangeRequest {
                        device_id: self.device.device_id.clone(),
                        channel,
                        from_seq,
                        to_seq,
                        from_part,
                        // Stamp through `AnswerRoutes::stamp` before forwarding so the
                        // answer returns to this connection.
                        ask: 0,
                    },
                    rid,
                }]
            }
            ClientMsg::SetPushSubscription { subscription } => {
                vec![Effect::SetPush {
                    device_id: self.device.device_id.clone(),
                    subscription,
                }]
            }
        }
    }
}

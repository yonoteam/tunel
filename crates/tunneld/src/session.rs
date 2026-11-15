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

/// The channel every device is on, carrying the activity map, heartbeats and
/// the acks for everything it asks for.
const CONTROL: &str = "control";

/// The frame kind that carries the activity map.
///
/// Taken from `proto` rather than spelled here. Both of these were their own
/// string literals, equal to the ones the control plane publishes under
/// because someone kept them equal; this file only ever reads them, so a
/// silent divergence would mean looking for a kind nothing sends — and the
/// symptom of that is a phone that draws no session list and says nothing.
const ACTIVITY_MAP: &str = proto::payload::MODELS;

/// The frame kind that carries a device's own notification opt-ins.
const NOTIFY_STATE: &str = proto::payload::NOTIFY_STATE;

#[derive(Debug)]
pub enum Effect {
    /// Verified admission intent for the dedicated dictation transport. The
    /// original frame lets CP re-verify and spend its own durable nonce log.
    DictateBegin {
        device_id: String,
        begin: proto::action::DictateBegin,
        frame: proto::frame::Frame,
    },
    ToClient(ServerMsg),
    ToCp(TunToCp),
    SetPush {
        device_id: String,
        subscription: String,
    },
    SetNotify {
        device_id: String,
        model_id: String,
        on: bool,
    },
    /// A device's signed `deploy_response` or `deploy_enroll`, bound for the
    /// updater over `card.sock`.
    ///
    /// Emitted by the signed deploy arms below — the same boundary that
    /// emits [`Effect::ToCp`] for `stop`, `launch` and the rest of the
    /// signed set, applied to the two deploy frame kinds `proto::update`
    /// defines. Consumed in `ws.rs`, which forwards it to `App::updater_tx`
    /// — the channel `cardlink.rs` drains onto the `card.sock` connection,
    /// or answers directly if no updater is configured or reachable.
    ToUpdater(proto::update::TunToUpdater),
    /// A device asked what is enrolled. A read, answered by this daemon out
    /// of its own registry rather than forwarded anywhere: the registry is
    /// this process's file, and the control plane has never seen it.
    ///
    /// `device_id` is the *asking* device, which the answer needs so it can
    /// mark the row the operator is holding — the one row that must never be
    /// offered a revoke control.
    ListDevices {
        device_id: String,
    },
    /// A device naming itself. `device_id` is the session's, never the body's:
    /// the kind is unsigned, so the session is the only thing that keeps one
    /// phone from relabelling another.
    Rename {
        device_id: String,
        name: String,
    },
    /// A device's signed instruction to remove **another** device, entirely.
    ///
    /// **The requester and the target are different devices, always**, and
    /// nothing downstream may collapse them. `requester` comes from the Noise
    /// session and names the phone in the operator's hand; `target` is read
    /// from *inside* the signed payload and names the device being removed.
    /// Requiring them to match would refuse every real revoke; taking the
    /// target from the frame envelope would let an approval given for one
    /// device be re-aimed at another in transit.
    ///
    /// `payload` and `sig` ride along verbatim, unparsed and un-re-encoded,
    /// because the root helper re-verifies them itself against its own copy
    /// of the registry rather than trusting this daemon's word — the same
    /// posture the updater takes with a deploy. Re-serializing a parsed copy
    /// would change the bytes the signature covers and turn every valid
    /// request into a bad one.
    Revoke {
        requester: String,
        target: String,
        nonce: String,
        payload: String,
        sig: String,
    },
}

/// Which sessions this device asked to be told about — state, like the
/// activity map, rather than something that just happened. Without it the
/// interface would draw its bells from whatever the app last remembered, and
/// two phones sitting on the same session would disagree about it.
///
/// Carries no seq: it is synthesised for one device rather than read out of
/// the channel's log, so claiming a position in that log would let it hide a
/// real frame behind the high-water mark. The ids are sorted, so an app
/// comparing this against what it holds does not redraw under the user's
/// fingers on an identical answer — and the sort is the `BTreeSet`'s, which
/// [`NotifyState`] preserves by collecting in iteration order rather than
/// restoring afterwards.
///
/// The body is built from [`NotifyState`], the type both crates read this kind
/// with, rather than from a `json!` literal that agreed with it by inspection.
/// This one was left behind when the rest of the server→device bodies were
/// ported, being the only one built outside the control plane.
pub fn notify_state_frame(models: &BTreeSet<String>) -> proto::frame::Frame {
    proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: CONTROL.to_string(),
        model_id: None,
        seq: 0,
        ts: proto::frame::now_ms(),
        kind: NOTIFY_STATE.to_string(),
        content_type: "application/json".to_string(),
        body: Some(
            NotifyState {
                models: models.iter().cloned().collect(),
            }
            .to_body(),
        ),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

// Which frame kinds are signed, the action word each must carry inside its
// signature, the word a refusal of each is filed under and where each goes are
// all read from `proto::command::CommandKind`'s table, the one the control
// plane reads too. A kind added to the enum and not described there fails to
// compile, and a kind described there and not given an arm in `handle` below
// fails to compile as well: both `match kind`s have no catch-all.

// The widest correlation token a device may put on a `read` (and on the other
// requests whose answers echo one), and why its width is the resident id's.
//
// Not a limit on what the token *says* — a nonce is the phone's own, and this
// boundary neither reads it nor has any use for it. It is a limit on **width**,
// and it exists because the size of the answer was settled somewhere else
// already. `tunel-cp`'s reader cuts a file window until the *serialized frame*
// fits the delivery ceiling, measuring against placeholders at least as wide
// as every field a later hand stamps: the resident id, the channel, and this
// nonce, echoed back. A nonce wider than that placeholder makes a frame bigger
// after it was measured to fit, and a 40 KiB one puts a 24 KiB window past
// `MAX_FRAME_BYTES` outright — so the answer never arrives, and the phone that
// asked sits on a spinner nothing ever stops.
//
// **Refused rather than trimmed.** A trimmed nonce correlates with nothing:
// the phone cannot match the answer to the question it asked, which is the
// failure `proto`'s `non_empty` already exists to prevent on this same field.
// An unanswered read is a state the app can see; an answer belonging to no
// question is not.
//
// The width is not this crate's to choose. It is
// `proto::payload::MAX_NONCE_BYTES`, the one home every crate that bounds a
// nonce names, and it must equal `crate::registry::MAX_MODEL_ID_LEN` because
// the reader measures with **one** placeholder width covering every stamped
// field, and the resident id already rides it: `tunel-cp`'s
// `read::MAX_STAMPED_BYTES` is defined as the proto constant. So the nonce is
// on the invariant the id is already on, and the assertion below fails the
// build if the two ever part, instead of a copy of the number with a note
// saying to keep the two in step, which is the shape that rots.
//
// Escaping is covered by the ceiling's own headroom rather than by a narrower
// bound. JSON escapes a control character to six bytes, so 128 bytes of nonce
// can serialize to 768 — 640 over the placeholder, and inside the 1024 bytes
// `MAX_DELIVER_BYTES` already holds back from `MAX_FRAME_BYTES`. The resident
// id cannot expand at all, `valid_model_id` admitting no character JSON
// escapes.
const _: () = assert!(proto::payload::MAX_NONCE_BYTES == crate::registry::MAX_MODEL_ID_LEN);

pub struct SessionState {
    device: Device,
    subscribed: HashSet<String>,
    // Per-channel high-water mark of the last seq handed to the client, via
    // either replay or live broadcast, and which parts of the record at
    // that mark have gone out. Closes the race between subscribing (which
    // replays the log as of that instant) and a frame landing in the live
    // broadcast channel in between: without it, that frame could be
    // delivered twice.
    //
    // A split record repeats its seq across several frames, so the mark by
    // itself can no longer answer "have I sent this" once more than one
    // frame can carry it — the part set says so precisely for the record
    // currently at the mark. Nothing below the mark needs remembering: a
    // channel never emits a new seq until every piece of the previous
    // record has gone out, live or replayed, so the set is cleared whenever
    // the mark advances.
    sent_hwm: HashMap<String, (u64, HashSet<u32>)>,
    /// The signed commands already carried out, shared with every other
    /// connection this daemon is holding.
    ///
    /// Per daemon and not per session, because a captured payload is replayed
    /// on a connection of its own: a set that lived and died with the session
    /// that first saw the command would refuse nothing at all.
    nonces: std::sync::Arc<proto::freshness::NonceLog>,
    /// This connection's id, as [`crate::answers::AnswerRoutes::next_id`]
    /// minted it. An app is opened by a connection and not by a device, so the
    /// control plane is told which.
    conn: u64,
    /// The origin this daemon is reached at (`Config::tunel_origin`), passed
    /// to the control plane with each open so it can name the app's origin.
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

    /// Names the connection this session runs on and the origin it is served
    /// from. `ws.rs` is the one caller that has either; a session built
    /// without them (most tests) carries connection `0` and no origin.
    pub fn for_connection(mut self, conn: u64, tunel_origin: String) -> Self {
        self.conn = conn;
        self.tunel_origin = tunel_origin;
        self
    }

    pub fn wants(&self, channel: &str) -> bool {
        self.subscribed.contains(channel)
    }

    /// Advances a channel's mark exactly as delivering `seq`/`part` would,
    /// whether that delivery was live or replayed. Shared by both paths so
    /// they can never disagree about what counts as already sent.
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

    /// Called for frames arriving on the live broadcast channel. Returns
    /// true iff this session is subscribed to the channel and hasn't
    /// already seen this piece (via replay or an earlier live frame), and
    /// advances the high-water mark when it does.
    ///
    /// A split record deliberately repeats its seq across several frames,
    /// told apart by `part`, so the mark alone can no longer answer "have I
    /// sent this": a piece at the mark is a duplicate only when it is the
    /// same piece — a later piece of the record the mark already reflects
    /// is still new. `part: None` keeps exactly today's behaviour, since a
    /// whole record has only one frame to compare against the mark.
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
                // A tail is answered from the store, not from the ring below.
                // The ring is memory: this daemon restarts on every deploy, and
                // a channel it has not carried since is simply absent from it —
                // which replays as complete and empty, so a conversation of a
                // thousand records opens to a blank screen with nothing saying
                // any are missing. The store outlives the daemon and is asked
                // instead, and its reply comes back through the control-plane
                // link rather than from here.
                //
                // A subscribe with no tail keeps the ring: that is a reconnect
                // carrying its own cursor, and `control`, whose log grows by
                // thousands of heartbeats a day and must never be read off
                // disk.
                //
                // Nothing is marked delivered for this channel, because nothing
                // is being sent from here. The store's reply reaches the device
                // on the direct channel without passing through this session,
                // so a mark set here would be a claim about frames this session
                // has not seen — and it would suppress a live frame below that
                // mark, which is the one failure that leaves a record nowhere.
                // A record published between this subscribe and the store's
                // read can therefore arrive twice, live and in the tail; the
                // app holds one entry per sequence and drops the repeat.
                let mut frames = if tail > 0 {
                    out.push(Effect::ToCp(TunToCp::TailRequest {
                        device_id: self.device.device_id.clone(),
                        channel: channel.clone(),
                        after_seq,
                        tail,
                        // Stamped by the connection handler (`AnswerRoutes::stamp`) before it reaches the control plane; the answer returns to the asking connection.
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
                // The activity map is state, not an event: what exists right
                // now, rather than something that just happened. The control
                // plane publishes it only when it changes — an identical map
                // redraws the phone's interface under whoever is using it — and
                // the app subscribes live, from the end of the stream, so
                // during a quiet spell a replay carries nothing and a freshly
                // opened app is never told what is running. It is sent here
                // instead, to whoever subscribes, and only if the replay above
                // did not already carry it.
                if channel == CONTROL {
                    // A map too large for one frame is held as all of its
                    // pieces, and goes as all of them: the app rejoins them.
                    let map = hub.latest_map(&channel);
                    if let Some(seq) = map.first().map(|f| f.seq) {
                        if !frames.iter().any(|f| f.seq == seq) {
                            // Ahead of the replayed frames, whose seqs are all
                            // higher: what a channel says has to arrive in the
                            // order it was said.
                            frames.splice(0..0, map);
                        }
                    }
                    // For the same reason, and by the same mechanism: this
                    // device's own opt-ins are state too, and nothing in the
                    // channel's log ever carries them.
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
                // Every signed kind carries authority a Noise session alone
                // does not establish. Launching and resuming create a process
                // with write authority over a directory; forgetting deletes a
                // trace irreversibly; compacting irreversibly discards the
                // detail of the conversation a model is working from, which a
                // stop does not — a stopped session resumes with its context
                // intact. Setting the harness's model is neither of those: it
                // is undone by one more tap, and "it changes what a resident
                // does and what it costs" describes `chat`, which is
                // deliberately unsigned. It is here because `chat` spends at
                // the configured rate and this reconfigures the rate — a
                // standing change to the terms every later turn runs under,
                // nearer to a launch fixing which harness a resident is than
                // to sending it a message — and because the choice is durable,
                // stored with the resident's record and re-applied on every
                // relaunch. Revoking a device is the least recoverable of the
                // set: it takes an enrolled identity out of the registry and
                // the WireGuard peer under it, and nothing on a phone can put
                // either back — re-enrolling is a pairing ceremony at the
                // machine. It is also the one command whose target is another
                // *device* rather than a resident, which is exactly why the
                // target has to sit inside the signature: read from the
                // envelope, an approval the operator gave for one device could
                // be re-aimed in transit at the phone they are holding. Asking
                // for the usage limits writes nothing and destroys nothing, but
                // it makes the server start harness processes — one per
                // harness, under the operator's own credentials — and starting
                // a process is what this set exists to sign; unsigned, a
                // captured frame would be a stream of harness starts anyone on
                // the link could replay. It is forwarded to the control plane
                // like `read`, which is the process that can start them.
                // Asking which models a launch row offers is signed for the
                // same reason: answering the Codex row starts a harness
                // process to ask it. Forwarded the same way.
                // Opening an app starts a process with write authority over
                // a folder, the reason `launch` is here; it also reaches the
                // control plane as its own message, because the answer
                // belongs to the connection that asked. All are verified
                // like a stop. The reasons for the rest are on their arms in
                // the `match kind` at the end of this one.
                //
                // Which kinds are signed is the command table's answer, read
                // here rather than listed.
                Some(kind) if matches!(kind.spec().auth, Auth::Signed { .. }) => {
                    let spec = kind.spec();
                    let Auth::Signed { nonce: rule, .. } = spec.auth else {
                        // The guard above has just said it is signed.
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })];
                    };
                    // `verify_body` hands back the parsed payload as well as
                    // proving the signature good; a deploy kind forwards that
                    // parsed value onward untouched (see the `DeployResponse`
                    // and `RootResponse` arms below), which is why it is kept
                    // alongside `body` rather than discarded the way the
                    // control-plane arm below discards it, forwarding the
                    // signed frame whole for the control plane to parse again.
                    let signed = frame.body.as_ref().and_then(|b| {
                        verify_body(&self.device.sign_pub, b).map(|payload| (b, payload))
                    });
                    let Some((body, payload)) = signed else {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("invalid signature on {} frame", frame.kind),
                        })];
                    };
                    // The signature is good, so these are this device's own
                    // bytes; what is left is whether they say a command. They
                    // are read here, with the same type the control plane
                    // reads them with, rather than field by field further in:
                    // a field defaulted downstream is a field nobody signed
                    // for, and the field that decides which resident dies is
                    // one of them.
                    //
                    // A payload that will not read is refused here and goes no
                    // further — the boundary whose job is stopping a malformed
                    // command does not then hand it one hop deeper — and the
                    // control plane is told what was refused so the refusal
                    // becomes a record in the operator's trace. It is a
                    // message rather than a write because this daemon is in a
                    // different trust domain and cannot take the control
                    // plane's registry lock.
                    //
                    // The device is named from the session and never from the
                    // frame, for the reason the `notify` arm below states:
                    // this ends up in a trace the operator reads, and a body
                    // that could name the device would let one enrolled phone
                    // author a record attributed to another.
                    let device_id = self.device.device_id.clone();
                    let Some(command) = spec.refused_as else {
                        // Unreachable while every signed kind has a refusal
                        // word, which `proto`'s table tests pin. Answered
                        // rather than asserted, because a missing word must
                        // not record a `launch` as a `stop`, and must not be a
                        // panic a device can reach.
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })];
                    };
                    // Where the record lands, and never the target of the
                    // command: it comes from the envelope, which no signature
                    // covers, so it is checked for shape here and resolved
                    // against the registry further in. An id that could not be
                    // a resident's names no session rather than minting one.
                    let on_session = frame
                        .model_id
                        .as_deref()
                        .filter(|id| crate::registry::valid_model_id(id))
                        .map(str::to_string);
                    // A refusal of a payload that verified and parsed carries
                    // that command's nonce, so the device that asked can
                    // match it; one that did not parse carries none.
                    let refused = move |reason, action: Option<&SignedAction>| {
                        vec![Effect::ToCp(TunToCp::Refused {
                            device_id,
                            command,
                            reason,
                            model_id: on_session,
                            nonce: action.and_then(|a| proto::link::carried_nonce(a.nonce())),
                        })]
                    };
                    // The class of malformation comes from the error the
                    // parse produced. The control plane classifies the same
                    // payload from the same place, so one frame cannot be
                    // reported as two different faults depending on which
                    // enforcer saw it.
                    let action = match SignedAction::from_signed_body(body) {
                        Ok(action) => action,
                        Err(err) => return refused(err.reason(), None),
                    };
                    // A payload signed for one action must not be re-kinded
                    // into another: the fields are closed per action, but the
                    // kind is what routes the frame, and the two saying
                    // different things is not a command this device asked for.
                    // The table's action word is the kind's own for every kind
                    // but `deploy_response`, whose fixed frame-kind word and
                    // signed `action` word (`deploy`) deliberately differ, and
                    // the words are injective, so a payload is accepted under
                    // exactly one kind. Checked before freshness and the spend,
                    // so a payload delivered under the wrong kind burns nothing.
                    if !kind.accepts(&action) {
                        return refused(RefusalReason::UnknownAction, Some(&action));
                    }
                    // A signature says who wrote a command and that nothing
                    // changed it; it says nothing about when. Without the
                    // freshness check, a payload captured once is a command
                    // that works for as long as the key stays enrolled. And
                    // inside that window it works once: the nonce was always
                    // in the signed bytes and was always only a correlation
                    // token, and spending it is what makes it mean something.
                    // `admit` judges freshness before it spends, so a stale
                    // command burns nothing, and it spends last, exactly when
                    // the command is about to be carried out. The nonce is
                    // spent against the session's device, across every kind.
                    //
                    // **A preview may carry no nonce, and an absent one spends
                    // nothing** (the table's `Optional`). A preview mints a URL
                    // rather than acknowledging a command run against a
                    // resident, so there is no in-flight request for a token to
                    // correlate with, and treating the empty string as a nonce
                    // would make the second preview a device ever asked for a
                    // replay of the first. What that leaves open is narrow and
                    // deliberate: a preview signed with no nonce is not
                    // single-use, and replaying one mints a fresh capability
                    // for a file the same device can already `read` over the
                    // session it is replaying on.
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
                                // The phone is told `stale`, the same word a
                                // command signed too long ago gets, because
                                // there is nothing useful it could do with a
                                // second one. The operator's server log is the
                                // only place the real cause — a device running
                                // an app older than this server — is visible,
                                // so it names the device and the kind the frame
                                // arrived as. See `proto::freshness::UNSTAMPED`.
                                tracing::warn!(
                                    device = %self.device.device_id,
                                    kind = %frame.kind,
                                    "a signed command carried no issued_at and was refused as stale; the device is running an app that predates the field"
                                );
                            }
                            return refused(reason, Some(&action));
                        }
                        // Not a refusal: the command is still single-use for as
                        // long as this daemon runs, and refusing the operator's
                        // stop because a file could not be written would be the
                        // worse failure by far. Said out loud because what was
                        // lost is the part that survives a restart.
                        Ok(Admitted::Spent(Persistence::InMemoryOnly(why))) => {
                            tracing::warn!(
                                device = %self.device.device_id,
                                error = %why,
                                "the nonce log could not be written; a replay is refused only until this daemon restarts"
                            );
                        }
                        Ok(Admitted::Spent(Persistence::Durable) | Admitted::NothingSpent) => {}
                    }
                    // Where the command goes. No catch-all, so a signed kind
                    // the table gains is given its destination here or does not
                    // compile; `every_kind_goes_where_its_spec_routes_it` holds
                    // this against the table's `route`. `accepts` has already
                    // tied the payload's variant to the kind, so the inner
                    // matches below cannot miss; they answer rather than panic
                    // all the same, since a panic here is one a device could
                    // reach.
                    match kind {
                        // Admits bounded audio buffers and local inference
                        // work. Separate from the control link: admission
                        // cannot put audio ahead of Stop, and CP needs the
                        // signed frame to independently verify and spend the
                        // begin command.
                        CommandKind::DictateBegin => match action {
                            SignedAction::DictateBegin(begin) => vec![Effect::DictateBegin {
                                device_id: self.device.device_id.clone(),
                                begin,
                                frame,
                            }],
                            other => refused(RefusalReason::UnknownAction, Some(&other)),
                        },
                        // Forwarded to the updater over `card.sock`, never to
                        // the control plane: neither a deploy nor an enrolment
                        // creates a resident process or touches a trace, so
                        // `TunToCp::Inbound` is the wrong destination for
                        // either. `payload` is the verified value `verify_body`
                        // handed back above, carried whole — the updater
                        // re-parses and re-checks it independently, including
                        // the inner `deploy_sig` this boundary never reads.
                        CommandKind::DeployResponse => {
                            vec![Effect::ToUpdater(proto::update::TunToUpdater::Response {
                                device_id: self.device.device_id.clone(),
                                payload,
                            })]
                        }
                        // Approves running one command as root, once the
                        // updater has verified the deploy key's own signature
                        // over it. Routed to the updater, never to the control
                        // plane. An approval must carry the inner signature the
                        // updater will verify; one without it is refused here
                        // as malformed rather than forwarded to be refused
                        // later. A decline needs none. The signature itself is
                        // the updater's to check.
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
                        // The enroll's own nonce rides into `Enroll` so the
                        // fingerprint the updater answers with can echo it —
                        // the phone's only way to correlate a fingerprint with
                        // the enroll attempt that asked for one, since a
                        // fingerprint is never stored and carries no sequence.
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
                        // Handled by this daemon and forwarded nowhere. The
                        // control plane owns residents; the device registry is
                        // this process's file, and the WireGuard peer under a
                        // device is reachable only through the root helper
                        // this process dials. Sending it to `tunel-cp` would
                        // be sending it to a process that cannot act on it.
                        //
                        // The requester is taken from the session and the
                        // target from inside the signature, and the two are
                        // deliberately allowed to differ — that is what a
                        // revoke *is*. Whether they may be equal is a decision
                        // about what a revoke means rather than about a frame,
                        // so it is made where the act is carried out
                        // (`revoke::run` refuses `self`) and not here.
                        CommandKind::RevokeDevice => match action {
                            SignedAction::RevokeDevice(revoke) => {
                                // The exact signed bytes and the signature over
                                // them, verbatim out of the envelope the device
                                // sent. `verify_body` has already proved both
                                // readable and good, so neither read can fail —
                                // answered rather than unwrapped all the same,
                                // since a panic here is one a device could reach.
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
                        // Starts a process with write authority over a folder.
                        // The opener is the connection and not the device: one
                        // phone with Safari and the installed app open has two,
                        // and the answer belongs to the one that asked. The
                        // signed frame travels whole because the control plane
                        // verifies and spends the nonce for itself.
                        CommandKind::OpenApp => vec![Effect::ToCp(TunToCp::OpenApp {
                            device_id: self.device.device_id.clone(),
                            conn: self.conn,
                            frame,
                            tunel_origin: self.tunel_origin.clone(),
                        })],
                        // Forwarded whole for the control plane to verify,
                        // parse and spend for itself.
                        CommandKind::Stop
                        | CommandKind::ApprovalResponse
                        | CommandKind::Launch
                        | CommandKind::Resume
                        | CommandKind::Forget
                        // Removes one or more resident records and trace
                        // history; its authority is identical whether it
                        // names one conversation or many.
                        | CommandKind::ForgetMany
                        // Targets one harness-native task by identity and
                        // generation.
                        | CommandKind::CancelNative
                        | CommandKind::Preview
                        | CommandKind::Compact
                        | CommandKind::SetHarnessModel
                        // Makes the server start harness processes to ask
                        // them a question.
                        | CommandKind::UsageLimits
                        // Starts a harness process (the Codex row) to ask
                        // which models it offers.
                        | CommandKind::LaunchModels => vec![Effect::ToCp(TunToCp::Inbound {
                            device_id: self.device.device_id.clone(),
                            frame,
                        })],
                        // Session kinds never reach the signed path: the guard
                        // on this arm admitted only a signed one.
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
                        | CommandKind::DeployCommit => vec![Effect::ToClient(ServerMsg::Error {
                            message: format!("clients may not send '{}' frames", frame.kind),
                        })],
                    }
                }
                // Unsigned like `chat`: authenticated by the Noise session and
                // the device's enrolment. They are reads, and the control plane
                // confines each to a root — the configured one for `browse`,
                // the resident's own working directory for `read`.
                //
                // A signature would buy nothing here that the Noise session has
                // not already established: the same registry entry authenticated
                // the handshake, this is the only place a signature is ever
                // verified, and none of these creates a process with write
                // authority, destroys a trace, or mints a bearer credential —
                // which is what the signed kinds are signed for. `read` in
                // particular answers over this same authenticated session and
                // never as a URL a holder could use outside it, which is the
                // property `preview` lacks and why it is signed instead.
                //
                // The body travels unexamined, the path included. Deliberately:
                // `browse.rs` is the single interpreter of a device-supplied
                // path and decides containment against a root this boundary does
                // not know. A check here would be a second reader to keep in
                // step, in a place with nothing to check against.
                //
                // The nonce below is the one exception, and it is a width and
                // never a meaning: nothing here reads what the token says or
                // decides anything by it. See the comment on the nonce-width
                // assertion above `SessionState` for why the
                // width has to be judged here — the answer's size is settled by
                // a measurement taken before this field is stamped onto it, and
                // this is the last place that can refuse a token too wide for
                // that measurement to have been true. A nonce that is present
                // but is not a string is left alone: it cannot be echoed onto
                // anything, because the control plane reads a read request into
                // a type whose `nonce` is a `String` and refuses it there.
                //
                // As with `notify` below, the exemption rests on the `device_id`
                // coming from the session and never from the frame. It is
                // sharper for `read` than for either of the others: a read
                // answers with the operator's file contents, so a body that
                // could name the device would let one enrolled phone choose who
                // receives them.
                //
                // `found_transcript` rides the same arm for the same reasons:
                // a page of a Claude Code conversation a resident started is a
                // read, answered with the operator's words to the device the
                // session names. Its `model_id` is a found id, which carries a
                // `/`; this boundary does not interpret it. Nor does it check
                // the `model_id` inside a signed body, so a signed command
                // naming a found id is forwarded like any other: what refuses
                // it is the control plane, where no registry record and no
                // shim has that id. Its answer is cut to a budget measured with
                // the nonce at the same width as a read's, so the same bound
                // holds. `resolve_paths` only checks the resident's file root
                // and answers this session; it mints and destroys nothing. Its
                // echoed nonce is measured at this same width.
                //
                // Which of them echo a nonce, and so have its width bounded
                // here, is the command table's answer: a session command
                // answered by nonce (`Spec::bounds_nonce_width`).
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
                        // Answered to the device and not reported to the control
                        // plane, unlike every other refusal at this boundary.
                        // `RefusedCommand` has no `Read` and `RefusalReason` no
                        // reading of "too wide" — the nearest, `WrongType`,
                        // means a field of the wrong JSON type, and this field
                        // is the right type. Both sets are closed and mirrored
                        // by hand on the phone, so a word invented here would
                        // reach an operator as a refusal the app has no sentence
                        // for. The device is told instead, which is what the
                        // spinner it is holding needs; the trace record waits on
                        // the vocabulary.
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
                // Unsigned, and for the opposite reason `open_app` is signed:
                // it only takes away what this same device's signed open
                // started, so a captured frame can end an app and never start
                // one. It names a screen so that a late close of an older
                // screen cannot stop a newer one. The device and the
                // connection come from the session, never from the body.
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
                // Unsigned like `browse` and `read`, and for the same reason:
                // it is a read. It creates no process, destroys nothing, and
                // mints no credential — the three things the signed set is
                // signed for. What it answers with is the list of devices
                // enrolled on this server, which every enrolled device is
                // already a member of; a signature would establish nothing the
                // Noise session and that enrolment have not.
                //
                // The body is not read at all, so there is nothing here for a
                // device to name. The answer is composed in `ws.rs` from the
                // registry and addressed to the asking device, whose id comes
                // from the session — the same rule `notify` and `read` rest
                // on, and it is what stops one enrolled phone asking for a
                // listing to be delivered to another.
                //
                // Revoking is a different matter entirely and is signed; see
                // the arm above.
                Some(CommandKind::ListDevices) => vec![Effect::ListDevices {
                    device_id: self.device.device_id.clone(),
                }],
                // Unsigned: a name is a label and authorises nothing. The
                // device is the session's, as with `notify`; a `device_id` in
                // the body is never read. The registry trims and bounds the
                // name, so only its presence is checked here.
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
                // Unsigned like `chat`: authenticated by the Noise session and
                // the device's enrolment. It is self-affecting — it changes
                // only where this device's own alerts go, creating nothing and
                // destroying nothing — so it does not warrant a signature.
                //
                // That exemption rests entirely on the `device_id` below coming
                // from the session rather than from the frame. A body that names
                // a device is not read: were it read, an unsigned frame could
                // rewrite somebody else's alerts and the signature would be the
                // only thing that had been holding that shut.
                Some(CommandKind::Notify) => {
                    let body = frame.body.clone().unwrap_or(serde_json::Value::Null);
                    let model_id = body.get("model_id").and_then(|m| m.as_str()).unwrap_or("");
                    if !crate::registry::valid_model_id(model_id) {
                        return vec![Effect::ToClient(ServerMsg::Error {
                            message: "notify needs a well-formed model_id".into(),
                        })];
                    }
                    // `on` is read strictly, and this is the whole of the fix
                    // for a defect the operator reported as a toggle that
                    // refuses to move.
                    //
                    // `as_bool()` answers `None` for `"true"` and for `1`, and
                    // the default this replaced read that as *off* — so a
                    // malformed frame silently disabled a device's alerts and
                    // persisted it. Nothing broke observably, which is the
                    // failure shape this codebase is least able to notice: the
                    // bell renders only from the `notify_state` echo and never
                    // optimistically, so the only symptom was a control that
                    // would not move and said nothing.
                    //
                    // Absent and mistyped are told apart because they are
                    // different faults to read about later, but both refuse:
                    // there is no value to act on, so acting on one is
                    // inventing it.
                    //
                    // Unknown fields are still tolerated. Only a *signed*
                    // payload rejects those, where a field the signer wrote
                    // and the server ignored changes the meaning of what was
                    // signed; rejecting them here would make every additive
                    // change to this body a version bump, and a bump is a
                    // wedged phone until somebody force-closes the app.
                    let refuse = |reason, message: &str| {
                        vec![
                            Effect::ToCp(TunToCp::Refused {
                                device_id: self.device.device_id.clone(),
                                command: RefusedCommand::Notify,
                                reason,
                                model_id: Some(model_id.to_string()),
                                nonce: None,
                            }),
                            // Answered as well as recorded. A refusal that
                            // only becomes a record reproduces the symptom
                            // being fixed — the control stays where it was
                            // with nothing said — and this arm already
                            // answers its other refusal this way.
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
                    // A well-formed id is not the same as a resident that
                    // exists, and the difference is what bounds the registry:
                    // an opt-in is a key kept for the life of the enrolment,
                    // and a name checked only for shape is one an enrolled
                    // device can mint an unlimited number of. The activity map
                    // is this server's own list of what exists, which is what
                    // the word means everywhere else here.
                    //
                    // A map this reader cannot read — none published yet, or
                    // one arriving as pieces of a split record — allows the
                    // frame. Silence is not evidence of absence: the window
                    // between a launch and the first map that names it is real,
                    // and it is exactly when the operator taps the bell on the
                    // session they have just started. Refusing there would fail
                    // for a reason nothing on either surface could explain.
                    // `Registry::MAX_NOTIFY_MODELS` is the bound that holds
                    // regardless of what this check can see.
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
                        // Track it here as well, so a resubscribe later in this
                        // same connection is answered with what the device just
                        // chose rather than what it held when it connected. The
                        // registry is still the authority: the echo that follows
                        // the write reports what actually persisted.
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
                // An app running the new build confirming that it works, so the
                // updater keeps the deploy rather than restoring the previous
                // build. Unsigned, deliberately: any enrolled device may
                // confirm, and the worst a captured frame can do is confirm a
                // build that some device already reached — the updater accepts
                // a commit only for the request it is waiting on, only before
                // its deadline. Requiring a signature would add a PIN or a
                // second tap after every deploy, which is the ceremony the
                // operator ruled out.
                //
                // As with `notify`, the device is the session's and never one
                // the body names: the updater logs which device confirmed, and
                // a body that could name it would let one phone confirm in
                // another's name. Only `request_id` is read.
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
                // A signed kind is taken by the first arm, whose guard reads
                // the table; listed here so this match needs no catch-all and
                // a kind the table gains must be placed.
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
                    | CommandKind::RootResponse,
                )
                // Not a command at all.
                | None => vec![Effect::ToClient(ServerMsg::Error {
                    message: format!("clients may not send '{}' frames", frame.kind),
                })],
            },
            ClientMsg::RangeRequest {
                channel,
                from_seq,
                to_seq,
                from_part,
            } => {
                vec![Effect::ToCp(TunToCp::RangeRequest {
                    device_id: self.device.device_id.clone(),
                    channel,
                    from_seq,
                    to_seq,
                    from_part,
                    // Stamped by the connection handler (`AnswerRoutes::stamp`) before it reaches the control plane; the answer returns to the asking connection.
                    ask: 0,
                })]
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

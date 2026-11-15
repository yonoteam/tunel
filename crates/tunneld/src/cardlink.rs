//! The client half of `card.sock` — `crates/tunel-updated/src/card.rs` is the
//! server this dials, on the same shape `crates/tunel-cp/src/daemon/link.rs`'s
//! `dial_loop` already established for the control-plane link: connect, serve
//! until the connection drops, and reconnect. Nothing here authenticates the
//! far end — `card.sock`'s own file mode is the whole authentication for this
//! channel; see `proto::update`'s module doc and `tunel_updated::card`'s.
//!
//! ## Why this must never take the tunnel down with it
//!
//! `App::updater_tx`'s receiver has to be drained regardless of whether an
//! updater is reachable at all — the same posture `App::cp_tx` is held to,
//! and for the same reason: a phone must keep chatting, browsing and
//! approving stops through a wedged or absent updater. [`run`] therefore
//! never propagates a connection failure upward; a missing `card.sock`, a
//! refusal, or a hang on read or write all end the same way, inside this
//! module's own reconnect loop, and the caller (`app::serve`'s select) sees
//! nothing but this future never returning.
//!
//! A `card_socket` left unset in config runs [`drain`] instead of ever
//! dialling anything. `drain` does more than discard: a `Response` is a
//! device's own signed approval of a card this server can never act on, and
//! answering it with nothing would leave the phone unable to tell "no
//! updater on this server" from "your approval was lost" — so `drain`
//! answers a `Response` directly with a `deploy_result` refusal, addressed
//! to the device that sent it, and only logs and drops the other two kinds
//! (`Enroll`/`Commit`; see [`drain`]'s own doc comment for why those stay
//! silent, by a different, already-established design).
//!
//! **This answers "unset," not "configured but not yet connected."** While
//! `card_socket` is set and [`dial_loop`] is still failing to `connect` (or
//! backed off between attempts), `rx` is not being polled at all — nothing
//! in the outer connect-retry loop reads it — so a `Response` sent during
//! that window queues in `updater_tx`'s own bounded buffer rather than being
//! answered immediately. This is the same characteristic `App::cp_tx` /
//! `cplink::run_unix` already has (its `cp_rx` is likewise only read once a
//! control-plane connection is accepted), so it is deliberate parity rather
//! than an oversight — measured directly against a `card.sock` that accepts
//! a connection and then never replies, `updater_tx` accepted 1069 of 5000
//! queued `Response`s before the 1070th blocked the sending device's own
//! connection handler indefinitely. That is a per-connection cost (one
//! device can only wedge itself), never a whole-tunnel one, but it is the
//! one real edge in "an unreachable updater costs nothing."
//!
//! ## Replay and duplicate publication
//!
//! `card.sock`'s own module doc: "on every fresh connection, this daemon's
//! state is replayed first." A redial after a drop, or a fresh `tunneld`
//! process entirely, both produce a fresh connection — so the very first
//! `Card`/`Result` on a new connection is very often the same one this
//! process already published on the `update` channel through a previous
//! one. Publishing it again would mint a second, higher sequence number for
//! content that has not changed, which is exactly the shape of surprise
//! a reader of a channel must be warned against
//! — nothing here promises a device that two different sequences mean two
//! different records, but nothing should manufacture that appearance
//! either. [`dial_loop`] keeps the **immediately preceding**
//! [`UpdaterToTun::Card`]/[`UpdaterToTun::Result`] it actually published, in
//! a variable that lives across reconnects (outside the per-connection
//! scope, unlike `pending` below, which is deliberately per-message rather
//! than per-connection), and compares a newly-received one against it **by
//! value** before publishing.
//!
//! **This is a last-value guard, not a history of everything ever
//! published.** `Card A, Result A, Card A` on one connection republishes the
//! second `Card A` at a fresh, wasted sequence — `last_published` holds
//! `Result A` by the time it arrives, so the comparison misses; two
//! identical consecutive `Result`s collapse to one, but that third value is
//! outside the window this guard actually covers. Measured directly.
//! Nothing here makes that shape unreachable in principle; what makes it
//! unreached in practice is `card.sock`'s own server
//! (`tunel_updated::card::poll_loop`), which pushes a live update only on a
//! transition away from what it itself last sent — a value it has already
//! sent does not arrive a second time except as the fresh-connection replay
//! this guard exists for, which is always a single value, never an
//! oscillating sequence. If that upstream behaviour ever changes, this
//! guard would need a small history rather than one slot; it does not have
//! one today.
//!
//! ## Sequence numbers on the `update` channel
//!
//! A `Card`/`Result` is published through [`crate::hub::Hub::ingest`], the
//! same function every other stored, replayable frame in this daemon goes
//! through — it assigns the real sequence via `ChannelLog::append`, exactly
//! as `control` and every `trace/<model_id>` channel do. This module always
//! hands it `seq: 0` and never invents one of its own, for a reason
//! learned the hard way: three separate places in this codebase once
//! inferred novelty, ordering or completeness from a sequence number alone,
//! and each was wrong. Deduplication here is done **before** a frame is
//! built at all, by comparing the updater's own values — never by reading
//! back a sequence `ingest` assigned to decide whether something is new.
//! [`handle_updater_msg`] does read `ingest`'s returned frame once, but only
//! to tell whether it was actually stored (`seq == 0` means it was not —
//! `ingest` drops a frame over `MAX_FRAME_BYTES` without appending it, and
//! this module never passes in a nonzero `seq` of its own), never to infer
//! anything about ordering or novelty from the number itself.
//!
//! A `Fingerprint`, by contrast, is never stored and never gets a real
//! sequence — it rides `Direct`/`seq: 0`, the same convention
//! `crates/tunel-cp/src/daemon/commands.rs`'s `read_frame` established for a
//! read's answer: nothing stores it, so no sequence would mean anything, and
//! a placeholder wider than the `update` channel's real high-water mark would
//! have a device announce a gap that was never there.
//!
//! ## The phone must intercept `deploy_fingerprint` above its channel cache
//!
//! [`fingerprint_frame`] puts a `seq: 0` `Direct` frame on `channel:
//! "update"` — a channel the phone subscribes to and caches like any other.
//! A cache that dedups a channel by sequence number treats every `seq: 0`
//! frame after the first as a repeat of it and drops it before a view ever
//! sees it, because nothing about `seq: 0` on its own distinguishes one
//! delivery from the next. **A second enroll attempt's fingerprint is
//! therefore silently unrenderable unless the phone intercepts this frame
//! kind above its channel cache** — the same way it must already intercept
//! a `read`'s answer above its own cache, gap check and rejoin — correlating
//! on the `nonce` this frame carries (echoed straight from the `deploy_enroll`
//! that asked for it), never on sequence or on frame identity, since two
//! different fingerprints at `seq: 0` are otherwise indistinguishable.
//!
//! This is a **requirement on the phone side, not something this module can
//! satisfy alone**, and it is not yet built there. The frame shape here
//! (`Direct`, `seq: 0`, matching every other answer nothing stores) is
//! correct on its own terms and must not change to work around a gap on the
//! other end of the link — the interception is the fix, and it belongs
//! wherever the phone's channel cache and connection layer live, not here.
//! Without it: every enroll attempt after the first on a given `tunneld`
//! process silently fails to show the operator a fingerprint to compare,
//! with nothing in this module or on the wire indicating why.

use crate::app::App;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::update::{
    DeployFingerprint, DeployOutcome, DeployResult, TunToUpdater, UpdaterToTun, DEPLOY_CARD,
    DEPLOY_FINGERPRINT, DEPLOY_RESULT, UPDATE,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

/// First delay before redialling after a *failed connection attempt*, doubled
/// up to [`RECONNECT_MAX`] — the same shape `tunel-cp`'s own `dial_loop` uses
/// for its mirror image of this link.
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(4);

/// Delay before redialling after a connection that *was* established later
/// drops. Deliberately the same short, fixed pause `tunel-cp`'s `dial_loop`
/// takes after `serve` returns rather than the failed-attempt backoff above:
/// this was a real connection, so nothing about a prior connection failure's
/// backoff applies, but redialling with no pause at all turns an updater that
/// accepts and immediately closes into a tight spin.
const RECONNECT_AFTER_DROP: Duration = RECONNECT_MIN;

/// Runs until `rx`'s every sender is dropped (the whole `App` going away),
/// never propagating a failure to the caller — see this module's own doc
/// comment for why. `card_socket` absent runs [`drain`] instead of ever
/// dialling anything.
pub async fn run(app: Arc<App>, card_socket: Option<PathBuf>, rx: mpsc::Receiver<TunToUpdater>) {
    match card_socket {
        Some(path) => dial_loop(app, path, rx).await,
        None => drain(app, rx).await,
    }
}

/// The no-updater fallback: every message `ws.rs` hands to `updater_tx` is
/// drained here so the channel never fills and blocks a device's connection
/// handler — see this module's own doc comment.
///
/// A `Response` is answered, not merely logged: it is a device's signed
/// approval of a card this server can never act on, and silence would leave
/// the phone unable to tell "no updater configured here" from "your
/// approval was lost." `Enroll` and `Commit` stay silent by a different,
/// already-established design: `tunel_updated::card`'s own doc for its
/// `Enroll` handler states plainly that `UpdaterToTun` has no error variant
/// for a refused enrollment, and the ceremony's whole security property
/// rests on the operator only proceeding from a fingerprint they were
/// actually shown — a missing fingerprint is already how "this did not
/// happen" is meant to read, with or without an updater at all. A `Commit`
/// with no updater has nothing to confirm: nothing was installed under a
/// watchdog here, so there is nothing to say back.
async fn drain(app: Arc<App>, mut rx: mpsc::Receiver<TunToUpdater>) {
    while let Some(msg) = rx.recv().await {
        match msg {
            TunToUpdater::Response { device_id, payload } => {
                tracing::warn!(
                    %device_id,
                    "no card_socket configured; answering a deploy_response with a refusal \
                     rather than leaving the phone unable to tell its approval apart from a \
                     lost one"
                );
                let frame = no_updater_refusal_frame(&payload);
                crate::cplink::deliver_direct(
                    &app.direct,
                    &app.dictation_direct,
                    &app.answers,
                    &device_id,
                    frame,
                )
                .await;
            }
            TunToUpdater::RootResponse { device_id, payload } => {
                tracing::warn!(
                    %device_id,
                    "no card_socket configured; answering a root_response with a refusal"
                );
                let frame = no_updater_root_refusal_frame(&payload);
                crate::cplink::deliver_direct(
                    &app.direct,
                    &app.dictation_direct,
                    &app.answers,
                    &device_id,
                    frame,
                )
                .await;
            }
            other => {
                tracing::warn!(
                    ?other,
                    "no card_socket configured; dropping a message meant for the updater"
                );
            }
        }
    }
}

/// The `deploy_result` refusal [`drain`] answers a `Response` with when no
/// updater is configured at all. `request_id`/`serial` are read best-effort
/// straight off the device's own payload, matching
/// `tunel_updated::card::refusal_result`'s own posture: a payload malformed
/// enough to lack either still deserves an answer saying nothing happened,
/// not a second silence stacked on the first.
fn no_updater_refusal_frame(payload: &serde_json::Value) -> Frame {
    let request_id = payload
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let serial = payload
        .get("serial")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let result = DeployResult {
        request_id,
        serial,
        outcome: DeployOutcome::Refused,
        message: "no updater is configured on this server; nothing was installed".to_string(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: false,
    };
    Frame {
        v: PROTO_V,
        channel: UPDATE.to_string(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: DEPLOY_RESULT.to_string(),
        content_type: "application/json".to_string(),
        body: serde_json::to_value(&result).ok(),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The `root_result` refusal [`drain`] answers a root response with when no
/// updater is configured: the phone's approval or decline is not left
/// looking like a lost one. Nothing ran.
fn no_updater_root_refusal_frame(payload: &serde_json::Value) -> Frame {
    let request_id = payload
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let result = proto::update::RootResult {
        request_id,
        outcome: proto::update::RootOutcome::Refused,
        exit_code: None,
        message: "no updater is set up on this computer".to_string(),
    };
    Frame {
        v: PROTO_V,
        channel: UPDATE.to_string(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: proto::update::ROOT_RESULT.to_string(),
        content_type: "application/json".to_string(),
        body: serde_json::to_value(&result).ok(),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Redials `path` until `rx`'s every sender is dropped. See this module's
/// doc comment for the reconnect and replay-dedup posture.
async fn dial_loop(app: Arc<App>, path: PathBuf, mut rx: mpsc::Receiver<TunToUpdater>) {
    let mut backoff = RECONNECT_MIN;
    let mut last_published: Option<UpdaterToTun> = None;
    let mut roots = RootSlots::default();
    // A message popped from `rx` that failed to write must not be lost: held
    // here and retried against the next connection before anything new is
    // read off `rx`, mirroring `cplink.rs`'s own `pending` — preserving
    // delivery order across an updater restart.
    let mut pending: Option<TunToUpdater> = None;

    loop {
        let stream = match tokio::net::UnixStream::connect(&path).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "could not reach the updater; retrying"
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_MAX);
                continue;
            }
        };
        backoff = RECONNECT_MIN;
        tracing::info!(path = %path.display(), "connected to the updater");
        let (read_half, mut write_half) = stream.into_split();

        if let Some(msg) = pending.take() {
            if write_updater_msg(&mut write_half, &msg).await.is_err() {
                tracing::warn!(
                    "could not resend a queued message to the updater; will retry on the next \
                     connection"
                );
                pending = Some(msg);
                tokio::time::sleep(RECONNECT_AFTER_DROP).await;
                continue;
            }
        }

        let mut lines = BufReader::new(read_half).lines();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    match line {
                        Ok(Some(l)) => {
                            match classify_line(&l) {
                                Line::Known(msg) => {
                                    handle_updater_msg(&app, msg, &mut last_published, &mut roots).await
                                }
                                Line::Unknown(op) => {
                                    tracing::warn!(
                                        op = %op,
                                        "card.sock: the updater sent a message type this \
                                         tunnel does not know; skipping it"
                                    );
                                }
                                Line::Malformed(err) => {
                                    tracing::warn!(
                                        error = %err,
                                        "card.sock: a line from the updater did not parse; \
                                         closing the connection rather than trying to \
                                         resynchronize"
                                    );
                                    break;
                                }
                            }
                        }
                        Ok(None) => {
                            tracing::warn!("the updater closed the connection; redialling");
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "card.sock: read from the updater failed; redialling"
                            );
                            break;
                        }
                    }
                }
                msg = rx.recv() => {
                    let Some(msg) = msg else {
                        // Every sender dropped: the App is going away.
                        return;
                    };
                    if write_updater_msg(&mut write_half, &msg).await.is_err() {
                        tracing::warn!(
                            "write to the updater failed; will retry on the next connection"
                        );
                        pending = Some(msg);
                        break;
                    }
                }
            }
        }
        tokio::time::sleep(RECONNECT_AFTER_DROP).await;
    }
}

/// The `op` tag of every [`UpdaterToTun`] variant this build understands.
/// A test pins it against the enum with a match that has no catch-all arm,
/// so a variant added there without being added here fails to compile.
const KNOWN_UPDATER_OPS: [&str; 5] = ["card", "result", "fingerprint", "root_card", "root_result"];

/// What one line from the updater turned out to be.
enum Line {
    Known(UpdaterToTun),
    /// A message type this build has never heard of. Skipped, not fatal: a
    /// newer updater may add one, and an older tunnel that hung up on it
    /// would lose its deploy channel until it was itself updated — which
    /// happens through that very channel.
    Unknown(String),
    /// Not JSON, no `op` tag, or a known type whose fields do not parse. The
    /// connection is closed rather than resynchronized, as it always was.
    Malformed(String),
}

/// Reads the envelope's `op` first, so an unknown type can be told apart
/// from a known one that is malformed.
fn classify_line(line: &str) -> Line {
    let value: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => return Line::Malformed(err.to_string()),
    };
    match value.get("op").and_then(serde_json::Value::as_str) {
        Some(op) if !KNOWN_UPDATER_OPS.contains(&op) => {
            // Bounded: the name goes into a log line.
            Line::Unknown(op.chars().take(64).collect())
        }
        _ => match serde_json::from_value::<UpdaterToTun>(value) {
            Ok(msg) => Line::Known(msg),
            Err(err) => Line::Malformed(err.to_string()),
        },
    }
}

/// Serializes `msg` as one NDJSON line and writes it, matching `cplink.rs`'s
/// own `write_cp_msg`. A `TunToUpdater::Response`'s `payload` travels exactly
/// as `serde`'s derived `Serialize` renders it — this function neither reads
/// nor reshapes it. That is deliberate, though not for byte-preservation
/// reasons: `session.rs`'s signature check already hands this module a
/// *parsed* `Value`, so the originally-signed bytes are gone before
/// `Effect::ToUpdater` exists at all, and the updater does not need them back
/// — it reconstructs `deploy_inner_string` from its own staging record and
/// reads only field *values* off this payload, never its serialized bytes.
/// This function's job is transport of those values, never a second opinion
/// on their shape.
async fn write_updater_msg(write_half: &mut OwnedWriteHalf, msg: &TunToUpdater) -> Result<(), ()> {
    let line = match serde_json::to_string(msg) {
        Ok(l) => l,
        Err(err) => {
            tracing::error!(
                error = %err,
                "card.sock: could not serialize a message for the updater; dropping it \
                 (retrying would not help)"
            );
            return Ok(());
        }
    };
    let mut line = line;
    line.push('\n');
    write_half
        .write_all(line.as_bytes())
        .await
        .map_err(|_| ())?;
    write_half.flush().await.map_err(|_| ())
}

/// Dispatches one parsed [`UpdaterToTun`]: a `Card`/`Result` is published on
/// the `update` channel (deduplicated against `last_published` — see the
/// module doc); a `Fingerprint` is sent directly to the one device it names.
async fn handle_updater_msg(
    app: &Arc<App>,
    msg: UpdaterToTun,
    last_published: &mut Option<UpdaterToTun>,
    roots: &mut RootSlots,
) {
    match &msg {
        UpdaterToTun::Card(_) | UpdaterToTun::Result(_) => {
            if last_published.as_ref() == Some(&msg) {
                // A replay of state this process already put on the
                // channel — see the module doc's "Replay and duplicate
                // publication" section.
                return;
            }
            let wake = is_new_card(last_published.as_ref(), &msg);
            let Some(frame) = publishable_frame(&msg) else {
                return;
            };
            let stored = app.hub.lock().await.ingest(frame);
            if stored.seq == 0 {
                // `ingest` drops a frame over `MAX_FRAME_BYTES` (or above
                // the protocol version) without appending it to the log —
                // see its own doc comment — and this module always hands it
                // `seq: 0`, so a frame that comes back still at `seq: 0` was
                // never actually stored. Marking `last_published` here
                // regardless would dedupe every future identical delivery
                // against content the channel never held: the channel would
                // then hold nothing for this request until a `tunneld`
                // restart cleared `last_published`. Leaving it unset instead
                // gives a later delivery — of this or a corrected value — a
                // fresh attempt.
                tracing::error!(
                    kind = %stored.kind,
                    "card.sock: the hub dropped an updater frame (likely oversized); not \
                     treating it as published so a later delivery is not deduplicated against \
                     content the channel never actually held"
                );
                return;
            }
            *last_published = Some(msg.clone());
            if wake {
                // Spawned: a push can wait out its send timeout per device,
                // and this loop is what reads the next card.
                tokio::spawn(notify_deploy_card(app.clone()));
            }
        }
        UpdaterToTun::Fingerprint {
            device_id,
            fingerprint,
            nonce,
        } => {
            let frame = fingerprint_frame(fingerprint, nonce);
            crate::cplink::deliver_direct(
                &app.direct,
                &app.dictation_direct,
                &app.answers,
                device_id,
                frame,
            )
            .await;
        }
        // Root requests ride the same channel with a dedup of their own, so
        // a replayed deploy card is not re-published because a root card came
        // between, and the reverse.
        UpdaterToTun::RootCard(_) | UpdaterToTun::RootResult(_) => {
            if roots.already_published(&msg) {
                return;
            }
            let wake = is_new_root_card(roots, &msg);
            let Some(frame) = publishable_frame(&msg) else {
                return;
            };
            let stored = app.hub.lock().await.ingest(frame);
            if stored.seq == 0 {
                tracing::error!(
                    kind = %stored.kind,
                    "card.sock: the hub dropped a root frame (likely oversized); not treating \
                     it as published"
                );
                return;
            }
            roots.record(&msg);
            if wake {
                tokio::spawn(notify_root_card(app.clone()));
            }
        }
    }
}

/// What was last published for root requests: the card and the result are
/// held apart, so a card replayed after its own result is still recognised
/// as a replay. Separate from the deploy slot by design.
#[derive(Default)]
struct RootSlots {
    card: Option<UpdaterToTun>,
    result: Option<UpdaterToTun>,
}

impl RootSlots {
    fn already_published(&self, msg: &UpdaterToTun) -> bool {
        match msg {
            UpdaterToTun::RootCard(_) => self.card.as_ref() == Some(msg),
            UpdaterToTun::RootResult(_) => self.result.as_ref() == Some(msg),
            _ => false,
        }
    }

    fn record(&mut self, msg: &UpdaterToTun) {
        match msg {
            UpdaterToTun::RootCard(_) => self.card = Some(msg.clone()),
            UpdaterToTun::RootResult(_) => self.result = Some(msg.clone()),
            _ => {}
        }
    }
}

/// Whether publishing `msg` should wake the phones: a root card for a request
/// other than the one last published. A result never wakes anyone.
fn is_new_root_card(roots: &RootSlots, msg: &UpdaterToTun) -> bool {
    let UpdaterToTun::RootCard(card) = msg else {
        return false;
    };
    !matches!(&roots.card, Some(UpdaterToTun::RootCard(last)) if last.request_id == card.request_id)
}

/// The wake-up for a new root card, to every subscribed device. Its own
/// function so a test can await it; the call site spawns it.
#[doc(hidden)]
pub async fn notify_root_card(app: Arc<App>) {
    crate::push::dispatch(
        &app,
        crate::push::NotifyScope::default(),
        crate::push::PushKind::RootRequested.as_wire(),
    )
    .await;
}

/// Whether publishing `msg` should wake the phones: a `Card` for a request
/// other than the one just published. A replay on a fresh connection is
/// caught by the equality guard before this is asked; this also keeps a card
/// that comes again with only its contents changed from waking anyone twice.
/// After a `tunneld` restart nothing has been published, so a card still
/// waiting wakes once more — a reminder, not a fault.
fn is_new_card(last_published: Option<&UpdaterToTun>, msg: &UpdaterToTun) -> bool {
    let UpdaterToTun::Card(card) = msg else {
        return false;
    };
    !matches!(last_published, Some(UpdaterToTun::Card(last)) if last.request_id == card.request_id)
}

/// The wake-up for a new deploy card, to every subscribed device: a deploy
/// is about the server, not one session, so no opt-in narrows it. Its own
/// function so a test can await it; the call site spawns it.
#[doc(hidden)]
pub async fn notify_deploy_card(app: Arc<App>) {
    crate::push::dispatch(
        &app,
        crate::push::NotifyScope::default(),
        crate::push::PushKind::DeployRequested.as_wire(),
    )
    .await;
}

/// Builds the `update`-channel [`Frame`] for a `Card` or `Result`, with
/// `seq: 0` — [`crate::hub::Hub::ingest`] assigns the real one on publish, the
/// same contract every other publisher of a stored frame in this crate is
/// held to. `None` for a `Fingerprint` (never published this way) or a
/// serialization failure (logged; nothing legitimate produces one).
fn publishable_frame(msg: &UpdaterToTun) -> Option<Frame> {
    let (kind, body) = match msg {
        UpdaterToTun::Card(card) => (DEPLOY_CARD, serde_json::to_value(card)),
        UpdaterToTun::Result(result) => (DEPLOY_RESULT, serde_json::to_value(result)),
        UpdaterToTun::RootCard(card) => (proto::update::ROOT_CARD, serde_json::to_value(card)),
        UpdaterToTun::RootResult(result) => {
            (proto::update::ROOT_RESULT, serde_json::to_value(result))
        }
        UpdaterToTun::Fingerprint { .. } => return None,
    };
    let body = match body {
        Ok(v) => v,
        Err(err) => {
            tracing::error!(
                error = %err,
                "card.sock: could not serialize an updater frame for the update channel"
            );
            return None;
        }
    };
    Some(Frame {
        v: PROTO_V,
        channel: UPDATE.to_string(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: kind.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    })
}

/// The `Direct`, `seq: 0` frame a `Fingerprint` becomes — see
/// `crates/tunel-cp/src/daemon/commands.rs`'s `read_frame` for the
/// established reasoning: nothing stores this frame, so no sequence would
/// mean anything, and a placeholder wider than the channel's real high-water
/// mark would announce a gap that isn't there. Carries both the fingerprint
/// and the echoed nonce: the phone's direct-answer path correlates strictly
/// by nonce and silently drops what it cannot correlate.
///
/// **A second call to this function in one process's lifetime produces a
/// frame indistinguishable, by sequence, from the first.** See the module
/// doc's "The phone must intercept `deploy_fingerprint` above its channel
/// cache" section — the frame shape here is not the thing to change; a
/// phone-side interception above the channel cache, correlating on `nonce`,
/// is.
fn fingerprint_frame(fingerprint: &str, nonce: &str) -> Frame {
    // A typed `DeployFingerprint`, not an ad hoc `serde_json::json!` — this is
    // the exact string the operator compares by eye at the desk during the
    // key ceremony, and `proto::update::DeployFingerprint` is now the one
    // statement of its shape, held to a conformance vector on both languages.
    // `.expect` rather than a fallible path: both fields are plain `String`s,
    // which `serde_json` cannot fail to serialize.
    let body = DeployFingerprint {
        fingerprint: fingerprint.to_string(),
        nonce: nonce.to_string(),
    };
    Frame {
        v: PROTO_V,
        channel: UPDATE.to_string(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: DEPLOY_FINGERPRINT.to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::to_value(&body).expect("DeployFingerprint serializes")),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, RecentRefusals};
    use crate::hub::Hub;
    use proto::update::DeployCard;
    use std::collections::HashMap;
    use tokio::sync::Mutex as TokioMutex;

    /// A minimal `App` with no live listeners — just the pieces
    /// `handle_updater_msg` actually reads (`hub`, `direct`), mirroring
    /// `tests/push.rs`'s own `app_for_test`. The returned `TempDir` need not
    /// outlive the call: nothing here touches the registry file.
    /// A nonce log under the test's own directory. Fresh per `App`, so no test
    /// here can spend a nonce another one is about to use.
    fn nonce_log(dir: &std::path::Path) -> std::sync::Arc<proto::freshness::NonceLog> {
        std::sync::Arc::new(
            proto::freshness::NonceLog::open(
                &dir.join("registry.json.nonces"),
                proto::freshness::FRESHNESS_WINDOW_MS,
            )
            .expect("a nonce log opens"),
        )
    }

    fn app_for_test() -> App {
        let dir = tempfile::tempdir().unwrap();
        let (cp_tx, _cp_rx) = mpsc::channel(1024);
        let (updater_tx, _updater_rx) = mpsc::channel(1024);
        App {
            hub: TokioMutex::new(Hub::new(64)),
            keys: proto::identity::Keys::generate(),
            registry_path: dir.path().join("registry.json"),
            cp_tx,
            updater_tx,
            direct: TokioMutex::new(HashMap::new()),
            dictation_direct: TokioMutex::new(HashMap::new()),
            answers: Default::default(),
            wg: crate::config::WgParams {
                server_pub: String::new(),
                endpoint: String::new(),
                subnet_base: "10.7.0".to_string(),
                dns: None,
            },
            vapid_pem: b"test-vapid-key-placeholder".to_vec(),
            registry_lock: TokioMutex::new(()),
            handshake_timeout: Duration::from_secs(10),
            refusals: RecentRefusals::default(),
            cp_link_refusals: std::sync::atomic::AtomicU64::new(0),
            previews: crate::preview::TokenStore::default(),
            dictation: crate::dictation::DictationIngressStore::default(),
            nonces: nonce_log(dir.path()),
            wg_helper_socket: dir.path().join("wg-helper.sock"),
            admin_socket: dir.path().join("admin.sock"),
            tunel_origin: "https://10.7.0.1:8443".to_string(),
            relays: crate::app_relay::AppRelays::for_test(21640..=21649),
            revoked: tokio::sync::broadcast::channel(8).0,
            test_tunnel_address_base: None,
            pairing: Default::default(),
        }
    }

    fn oversized_card() -> UpdaterToTun {
        UpdaterToTun::Card(DeployCard {
            request_id: "req-huge".to_string(),
            bundle_sha256: "a".repeat(64),
            short_hash: "aaaaaaaaaaaa".to_string(),
            serial: 1,
            targets: vec![],
            staged_at: 0,
            expires_at: 0,
            provenance: "test".to_string(),
            claimed_commit: None,
            // Comfortably over `MAX_FRAME_BYTES` (56 KiB) once the rest of
            // the frame's fields are serialized alongside it.
            claimed_summary: Some("x".repeat(80 * 1024)),
            watchdog: false,
            previous_rollback_failed: false,
        })
    }

    fn card(request_id: &str, serial: u64) -> UpdaterToTun {
        UpdaterToTun::Card(DeployCard {
            request_id: request_id.to_string(),
            bundle_sha256: "a".repeat(64),
            short_hash: "aaaaaaaaaaaa".to_string(),
            serial,
            targets: vec![],
            staged_at: 0,
            expires_at: 0,
            provenance: "test".to_string(),
            claimed_commit: None,
            claimed_summary: None,
            watchdog: false,
            previous_rollback_failed: false,
        })
    }

    /// A deploy card wakes the phones once per request: the first card, and a
    /// card for a different request after a result or another card — never a
    /// result, and never the same request's card again.
    #[test]
    fn only_a_card_for_a_new_request_wakes_the_phones() {
        let result = UpdaterToTun::Result(DeployResult {
            request_id: "req-1".to_string(),
            serial: 1,
            outcome: DeployOutcome::Installed,
            message: "installed".to_string(),
            candidate_build: None,
            reason: None,
            outstanding_rollback_failure: false,
        });
        assert!(is_new_card(None, &card("req-1", 1)));
        assert!(!is_new_card(Some(&card("req-1", 1)), &card("req-1", 2)));
        assert!(is_new_card(Some(&card("req-1", 1)), &card("req-2", 2)));
        assert!(is_new_card(Some(&result), &card("req-2", 2)));
        assert!(!is_new_card(None, &result));
        assert!(!is_new_card(Some(&card("req-1", 1)), &result));
    }

    /// The wiring, not the decision: a new card published through
    /// `handle_updater_msg` does reach the push path. The subscription's
    /// endpoint is fake and the VAPID key a placeholder, so the attempt shows
    /// up as one recorded failure against the device.
    #[tokio::test]
    async fn a_published_card_reaches_the_push_path() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(App {
            registry_path: dir.path().join("registry.json"),
            ..app_for_test()
        });
        let device = {
            let mut reg = crate::registry::Registry::load_or_create(&app.registry_path).unwrap();
            let device = reg
                .enroll("phone", &[7; 32], &hex::encode([9; 32]))
                .unwrap();
            reg.set_push_subscription(
                &device.device_id,
                r#"{"endpoint":"https://web.push.apple.com/phone"}"#,
            )
            .unwrap();
            device.device_id
        };
        let mut last_published = None;

        handle_updater_msg(
            &app,
            card("req-1", 1),
            &mut last_published,
            &mut RootSlots::default(),
        )
        .await;

        let failures = || {
            crate::registry::Registry::load_or_create(&app.registry_path)
                .map(|reg| reg.push_failures(&device))
                .map_err(|e| e.to_string())
        };
        proto::testing::wait_async("the card's wake-up was attempted", || async {
            Ok((failures()? == 1).then_some(()))
        })
        .await;
    }

    /// Property: a `Card`/`Result` the hub actually drops (oversized, in this
    /// case) is not marked as `last_published`. Directly exercises
    /// `handle_updater_msg` against a bare `App`, at the level the bug
    /// actually lived at, rather than through a whole daemon and socket.
    ///
    /// Mutation: in `handle_updater_msg`, discard `ingest`'s returned frame
    /// and unconditionally run `*last_published = Some(msg.clone());` after
    /// every `ingest` call (removing the `stored.seq == 0` check entirely).
    /// Run by hand: `last_published` then holds the oversized `Card` after
    /// this call, where the fixed code leaves it `None` — this test's
    /// `assert!(last_published.is_none(), ...)` fails.
    #[tokio::test]
    async fn an_oversized_frame_is_dropped_and_not_marked_published() {
        let app = Arc::new(app_for_test());
        let mut last_published: Option<UpdaterToTun> = None;

        handle_updater_msg(
            &app,
            oversized_card(),
            &mut last_published,
            &mut RootSlots::default(),
        )
        .await;

        assert!(
            last_published.is_none(),
            "an oversized frame the hub never stored was marked as published anyway: \
             {last_published:?}"
        );
        let frames = match app.hub.lock().await.replay(UPDATE, 0, 0) {
            proto::replay::Replay::Complete(frames) => frames,
            proto::replay::Replay::Truncated { available, .. } => available,
        };
        assert!(
            frames.is_empty(),
            "an oversized frame was stored on the update channel anyway: {frames:?}"
        );

        // Because `last_published` was correctly left unset, the identical
        // oversized value gets a fresh attempt rather than being silently
        // short-circuited by the equality-dedup guard — still dropped
        // (still oversized), but genuinely retried rather than permanently
        // poisoned for the life of this process.
        handle_updater_msg(
            &app,
            oversized_card(),
            &mut last_published,
            &mut RootSlots::default(),
        )
        .await;
        assert!(last_published.is_none());
    }

    /// Property: a `Card`/`Result` the hub actually stores IS marked as
    /// `last_published`, so the dedup guard in the module doc's "Replay and
    /// duplicate publication" section still works for the ordinary case —
    /// this is the sibling assertion to the oversized test above, and
    /// without it that test alone would also pass an implementation that
    /// never marks anything as published at all.
    #[tokio::test]
    async fn a_normally_sized_frame_is_marked_published() {
        let app = Arc::new(app_for_test());
        let mut last_published: Option<UpdaterToTun> = None;
        let msg = UpdaterToTun::Result(DeployResult {
            request_id: "req-small".to_string(),
            serial: 1,
            outcome: DeployOutcome::Installed,
            message: "installed".to_string(),
            candidate_build: None,
            reason: None,
            outstanding_rollback_failure: false,
        });

        handle_updater_msg(
            &app,
            msg.clone(),
            &mut last_published,
            &mut RootSlots::default(),
        )
        .await;

        assert_eq!(last_published, Some(msg));
        let frames = match app.hub.lock().await.replay(UPDATE, 0, 0) {
            proto::replay::Replay::Complete(frames) => frames,
            proto::replay::Replay::Truncated { available, .. } => available,
        };
        assert_eq!(frames.len(), 1);
    }

    /// Property: `KNOWN_UPDATER_OPS` names exactly the `op` tag every
    /// `UpdaterToTun` variant serializes with. The match has no catch-all
    /// arm, so a new variant fails to compile here until it is listed.
    ///
    /// Mutation: drop `"fingerprint"` from `KNOWN_UPDATER_OPS` — the
    /// fingerprint arm's assertion fails, and every fingerprint would be
    /// skipped as unknown.
    #[test]
    fn known_updater_ops_name_every_variant() {
        let samples = [
            card("r", 1),
            UpdaterToTun::Result(DeployResult {
                request_id: "r".to_string(),
                serial: 1,
                outcome: DeployOutcome::Installed,
                message: String::new(),
                candidate_build: None,
                reason: None,
                outstanding_rollback_failure: false,
            }),
            UpdaterToTun::Fingerprint {
                device_id: "d".to_string(),
                fingerprint: "f".to_string(),
                nonce: "n".to_string(),
            },
            UpdaterToTun::RootCard(proto::update::RootCard {
                request_id: "r".to_string(),
                model_id: None,
                argv: vec!["true".to_string()],
                cwd: "/".to_string(),
                requested_at: 1,
                expires_at: 2,
            }),
            UpdaterToTun::RootResult(proto::update::RootResult {
                request_id: "r".to_string(),
                outcome: proto::update::RootOutcome::Declined,
                exit_code: None,
                message: String::new(),
            }),
        ];
        for msg in samples {
            match &msg {
                UpdaterToTun::Card(_)
                | UpdaterToTun::Result(_)
                | UpdaterToTun::RootCard(_)
                | UpdaterToTun::RootResult(_)
                | UpdaterToTun::Fingerprint { .. } => {}
            }
            let line = serde_json::to_string(&msg).unwrap();
            let op = serde_json::from_str::<serde_json::Value>(&line).unwrap()["op"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(
                KNOWN_UPDATER_OPS.contains(&op.as_str()),
                "{op} is an UpdaterToTun variant but not in KNOWN_UPDATER_OPS"
            );
            assert!(matches!(classify_line(&line), Line::Known(m) if m == msg));
        }
        assert_eq!(KNOWN_UPDATER_OPS.len(), 5);
        assert!(matches!(
            classify_line(r#"{"op":"something_new"}"#),
            Line::Unknown(op) if op == "something_new"
        ));
        assert!(matches!(
            classify_line(r#"{"op":"card"}"#),
            Line::Malformed(_)
        ));
        assert!(matches!(
            classify_line(r#"{"no_op":1}"#),
            Line::Malformed(_)
        ));
        assert!(matches!(classify_line("not json"), Line::Malformed(_)));
    }

    /// Pins `fingerprint_frame`'s body to exactly the two fields it has
    /// always sent — `fingerprint` and `nonce`, nothing else — now that it is
    /// built from `proto::update::DeployFingerprint` rather than a bare
    /// `serde_json::json!`. This is the wire shape a conformance vector
    /// (`crates/proto/tests/vectors/proto-update/deploy_fingerprint.json`)
    /// holds the TypeScript reader to; a mismatch here would mean the two had
    /// silently drifted apart.
    ///
    /// Property: the body is `{"fingerprint": …, "nonce": …}` and carries no
    /// `device_id` — that field belongs to the card.sock `Fingerprint`
    /// variant this frame is built from, not to the `Direct` frame itself,
    /// which is already addressed to one device's own socket.
    ///
    /// Mutation: add `device_id` back into `DeployFingerprint`, or into the
    /// body this function builds — this test's `assert_eq!` against the
    /// two-field `json!` fails immediately, since the bodies would no longer
    /// be equal as `serde_json::Value`s.
    #[test]
    fn fingerprint_frame_body_is_exactly_fingerprint_and_nonce() {
        let frame = fingerprint_frame("SHA256:abcd1234", "n-enroll-1");
        assert_eq!(frame.kind, DEPLOY_FINGERPRINT);
        assert_eq!(frame.channel, UPDATE);
        assert_eq!(
            frame.seq, 0,
            "a direct answer must not claim a channel position"
        );
        assert_eq!(
            frame.body,
            Some(serde_json::json!({
                "fingerprint": "SHA256:abcd1234",
                "nonce": "n-enroll-1",
            })),
        );
    }
    fn root_card(request_id: &str) -> UpdaterToTun {
        UpdaterToTun::RootCard(proto::update::RootCard {
            request_id: request_id.to_string(),
            model_id: None,
            argv: vec!["true".to_string()],
            cwd: "/".to_string(),
            requested_at: 1,
            expires_at: 2,
        })
    }

    fn root_result(request_id: &str) -> UpdaterToTun {
        UpdaterToTun::RootResult(proto::update::RootResult {
            request_id: request_id.to_string(),
            outcome: proto::update::RootOutcome::Declined,
            exit_code: None,
            message: String::new(),
        })
    }

    async fn update_frames(app: &App) -> Vec<Frame> {
        match app.hub.lock().await.replay(UPDATE, 0, 0) {
            proto::replay::Replay::Complete(frames) => frames,
            proto::replay::Replay::Truncated { available, .. } => available,
        }
    }

    /// Property: a root card is published on the `update` channel as kind
    /// `root_card`, and its wake-up reaches the push path.
    ///
    /// Mutation: return `None` from `publishable_frame` for `RootCard`; the
    /// channel then holds no frame. Drop the `tokio::spawn(notify_root_card...)`
    /// call; the push is never attempted and the wait expires.
    #[tokio::test]
    async fn a_root_card_is_published_and_wakes_a_push() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(App {
            registry_path: dir.path().join("registry.json"),
            ..app_for_test()
        });
        let device = {
            let mut reg = crate::registry::Registry::load_or_create(&app.registry_path).unwrap();
            let device = reg
                .enroll("phone", &[7; 32], &hex::encode([9; 32]))
                .unwrap();
            reg.set_push_subscription(
                &device.device_id,
                r#"{"endpoint":"https://web.push.apple.com/phone"}"#,
            )
            .unwrap();
            device.device_id
        };
        let (mut last, mut roots) = (None, RootSlots::default());

        handle_updater_msg(&app, root_card("root-1"), &mut last, &mut roots).await;

        let frames = update_frames(&app).await;
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].kind, proto::update::ROOT_CARD);
        assert!(last.is_none(), "the deploy slot is not the root one");
        proto::testing::wait_async("the root card's wake-up was attempted", || async {
            let reg = crate::registry::Registry::load_or_create(&app.registry_path)
                .map_err(|e| e.to_string())?;
            Ok((reg.push_failures(&device) == 1).then_some(()))
        })
        .await;
    }

    /// Property: a deploy card replayed after a root card is not re-ingested
    /// and the root card does not disturb the deploy slot. A root card
    /// replayed after its own result is likewise not re-ingested.
    ///
    /// Mutation: store a root card in `last_published` instead of the root
    /// slots; the replayed deploy card then publishes a third frame.
    #[tokio::test]
    async fn root_messages_have_their_own_dedup_slots() {
        let app = Arc::new(app_for_test());
        let (mut last, mut roots) = (None, RootSlots::default());

        handle_updater_msg(&app, card("req-1", 1), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_card("root-1"), &mut last, &mut roots).await;
        assert_eq!(last, Some(card("req-1", 1)));
        handle_updater_msg(&app, card("req-1", 1), &mut last, &mut roots).await;
        assert_eq!(update_frames(&app).await.len(), 2);

        handle_updater_msg(&app, root_result("root-1"), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_card("root-1"), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_result("root-1"), &mut last, &mut roots).await;
        let frames = update_frames(&app).await;
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[2].kind, proto::update::ROOT_RESULT);
    }

    fn root_outcome(request_id: &str, outcome: proto::update::RootOutcome) -> UpdaterToTun {
        UpdaterToTun::RootResult(proto::update::RootResult {
            request_id: request_id.to_string(),
            outcome,
            exit_code: (outcome == proto::update::RootOutcome::Ran).then_some(0),
            message: String::new(),
        })
    }

    /// Property: an approved command's `running` result and the final `ran`
    /// result for the same request both reach the channel, in that order: the
    /// result dedup does not take the second for a repeat of the first. A
    /// `running` result the updater replays on a reconnect is not published
    /// twice.
    ///
    /// Mutation: make `RootSlots::already_published` compare results by
    /// `request_id` alone. Run: the `ran` frame is swallowed and the count is
    /// two.
    #[tokio::test]
    async fn a_running_result_and_the_final_result_both_reach_the_device() {
        use proto::update::RootOutcome::{Ran, Running};
        let app = Arc::new(app_for_test());
        let (mut last, mut roots) = (None, RootSlots::default());

        handle_updater_msg(&app, root_card("root-1"), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_outcome("root-1", Running), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_outcome("root-1", Running), &mut last, &mut roots).await;
        handle_updater_msg(&app, root_outcome("root-1", Ran), &mut last, &mut roots).await;

        let frames = update_frames(&app).await;
        let kinds: Vec<_> = frames
            .iter()
            .map(|f| {
                let outcome = f.body.as_ref().and_then(|b| b["outcome"].as_str());
                (f.kind.clone(), outcome.map(str::to_string))
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                (proto::update::ROOT_CARD.to_string(), None),
                (
                    proto::update::ROOT_RESULT.to_string(),
                    Some("running".to_string())
                ),
                (
                    proto::update::ROOT_RESULT.to_string(),
                    Some("ran".to_string())
                ),
            ]
        );
    }

    /// Property: only a root card for a request other than the one last
    /// published wakes a device. A result never does.
    ///
    /// Mutation: make `is_new_root_card` return true for a result.
    #[test]
    fn only_a_new_root_card_wakes_a_device() {
        let mut roots = RootSlots::default();
        assert!(is_new_root_card(&roots, &root_card("a")));
        assert!(!is_new_root_card(&roots, &root_result("a")));
        roots.card = Some(root_card("a"));
        assert!(!is_new_root_card(&roots, &root_card("a")));
        assert!(is_new_root_card(&roots, &root_card("b")));
    }

    /// Property: with no updater configured, a root response is answered with
    /// a refused `root_result` naming the request, rather than silence.
    #[test]
    fn a_root_response_with_no_updater_is_answered_with_a_refused_result() {
        let frame = no_updater_root_refusal_frame(&serde_json::json!({"request_id": "root-1"}));
        assert_eq!(frame.kind, proto::update::ROOT_RESULT);
        let result: proto::update::RootResult =
            serde_json::from_value(frame.body.unwrap()).unwrap();
        assert_eq!(result.request_id, "root-1");
        assert_eq!(result.outcome, proto::update::RootOutcome::Refused);
    }
}

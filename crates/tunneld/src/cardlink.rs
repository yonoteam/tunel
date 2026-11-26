//! Connect to the updater's `card.sock`, serve until disconnect and retry.
//! The socket's filesystem permissions authenticate this link, as described
//! in `proto::update`. No protocol-level peer authentication occurs here.
//!
//! Keep updater failures inside this reconnect loop so an absent or wedged
//! updater cannot terminate the tunnel's other services. With no configured
//! socket, [`drain`] consumes the queue, directly refusing deploy and root
//! responses. The [`drain`] task logs and drops enrolments because the protocol
//! has no enrolment-error reply and the operator must compare the displayed
//! fingerprint at the desk before trusting a key. A commit without an updater
//! has no pending watchdog install to confirm. Updater failures do not complete
//! this future, so `app::serve`'s select continues serving the tunnel's other
//! services.
//!
//! When a socket is configured but unreachable, the retry loop does not poll
//! `rx`, so responses queue instead of receiving an immediate refusal. In a
//! measurement against a socket that accepted but never replied, `updater_tx`
//! accepted 1069 of 5000 responses before the 1070th indefinitely blocked the
//! sending connection handler. That blocked handler affects only that device
//! connection, not the tunnel's other handlers. The control-plane queue has the
//! same connected-only drain.
//!
//! The updater replays state on every connection. Compare deploy cards and
//! results by value against the last successfully published deploy message
//! across reconnects. This suppresses consecutive duplicate publication but
//! does not deduplicate history: `Card A, Result A, Card A` republishes the
//! last card, as measured. The updater normally sends only state transitions
//! and one current value on reconnect. A protocol that replays oscillating
//! values would require more history here. Root cards and results use their
//! own independent slots.
//!
//! Publish replayable frames with sequence zero and let [`crate::hub::Hub`]
//! assign the stored sequence. Deduplicate updater values before frame
//! construction, never by sequence: appending a replayed value would assign
//! a higher sequence even though its content had not changed. The returned
//! sequence is checked only for storage success: zero means the hub dropped
//! this zero-input frame without appending it, including oversized frames.
//!
//! Fingerprints are direct, unstored frames with sequence zero. A positive
//! placeholder would announce a false gap. The phone's connection layer
//! intercepts `deploy_fingerprint` before caching, replay-gap checks and
//! rejoin, correlating by the echoed enrolment nonce. Otherwise every reply
//! after the first could be discarded as a duplicate sequence-zero frame.

use crate::app::App;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::update::{
    DeployFingerprint, DeployOutcome, DeployResult, TunToUpdater, UpdaterToTun, DEPLOY_CARD,
    DEPLOY_FINGERPRINT, DEPLOY_RESULT, ROOT_CARD, ROOT_RESULT, UPDATE,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

/// Double the delay after failed connections up to [`RECONNECT_MAX`],
/// as on the control plane's dial loop.
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(4);

/// After an established connection drops, use a fixed short delay rather
/// than failed-connect backoff. This prevents a busy reconnect loop if
/// the updater accepts and immediately closes.
const RECONNECT_AFTER_DROP: Duration = RECONNECT_MIN;

/// The reconnect loop keeps connection failures local so the tunnel keeps
/// serving. With no configured socket, it drains the queue instead of
/// connecting. Once the queue is being polled, dropping every sender ends the
/// loop.
pub async fn run(app: Arc<App>, card_socket: Option<PathBuf>, rx: mpsc::Receiver<TunToUpdater>) {
    match card_socket {
        Some(path) => dial_loop(app, path, rx).await,
        None => drain(app, rx).await,
    }
}

/// Consume the updater queue when no socket is configured so device
/// handlers cannot block on a full queue. Refuse deploy and root
/// responses directly to distinguish an unavailable updater from a lost
/// approval. Enrolments have no error reply and trust cannot proceed
/// without a fingerprint. Commits have no pending install to confirm.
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

/// Return a refusal even when `request_id` or `serial` is missing. Read
/// correlation fields best effort from the already parsed payload, as
/// the updater's `refusal_result` does.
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

/// Answer an approval or decline when no updater is configured so the
/// phone receives a refusal rather than an unexplained missing result.
/// No root command has run.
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

async fn dial_loop(app: Arc<App>, path: PathBuf, mut rx: mpsc::Receiver<TunToUpdater>) {
    let mut backoff = RECONNECT_MIN;
    let mut last_published: Option<UpdaterToTun> = None;
    let mut roots = RootSlots::default();
    // Retain failed writes across reconnects and resend before dequeuing
    // new messages, preserving delivery order as `cplink` does.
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

/// An exhaustive test match checks this list against every `UpdaterToTun`
/// variant, requiring updates when the enum gains a variant.
const KNOWN_UPDATER_OPS: [&str; 5] = ["card", "result", "fingerprint", "root_card", "root_result"];

enum Line {
    Known(UpdaterToTun),
    /// An unknown type, skipped so a newer updater does not disconnect an older
    /// tunnel from the deploy channel it needs to update itself.
    Unknown(String),
    /// Close on invalid JSON, a missing tag, or malformed fields of a known
    /// type rather than attempting to resynchronize.
    Malformed(String),
}

/// Read the envelope tag before decoding known fields to distinguish
/// unknown operations from malformed known messages.
fn classify_line(line: &str) -> Line {
    let value: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => return Line::Malformed(err.to_string()),
    };
    match value.get("op").and_then(serde_json::Value::as_str) {
        Some(op) if !KNOWN_UPDATER_OPS.contains(&op) => {
            // Bound untrusted operation text before logging it.
            Line::Unknown(op.chars().take(64).collect())
        }
        _ => match serde_json::from_value::<UpdaterToTun>(value) {
            Ok(msg) => Line::Known(msg),
            Err(err) => Line::Malformed(err.to_string()),
        },
    }
}

/// Transport parsed values without reshaping them. The original outer
/// signed bytes were verified in `session.rs` and are no longer needed
/// here. The updater reconstructs the inner signing string from its own
/// record and verifies `deploy_sig` or `root_sig` against that string,
/// using payload field values rather than this serialization's bytes.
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

async fn handle_updater_msg(
    app: &Arc<App>,
    msg: UpdaterToTun,
    last_published: &mut Option<UpdaterToTun>,
    roots: &mut RootSlots,
) {
    match &msg {
        UpdaterToTun::Card(_) | UpdaterToTun::Result(_) => {
            if last_published.as_ref() == Some(&msg) {
                return;
            }
            let wake = is_new_card(last_published.as_ref(), &msg);
            let Some(frame) = publishable_frame(&msg) else {
                return;
            };
            let stored = app.hub.lock().await.ingest(frame);
            if stored.seq == 0 {
                // All input frames have sequence zero. A returned zero means the hub
                // dropped the frame because of its size or protocol version, so do not
                // record it as published. Otherwise all
                // identical later deliveries would be suppressed until daemon restart
                // even though no device could replay the content.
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
                // Keep push-send timeouts off the loop that reads subsequent cards.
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
        // Keep root and deploy deduplication separate so intervening messages
        // of one kind do not cause re-publication of the other.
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

/// Separate root card and result slots recognize a replayed card even
/// after its result. Neither modifies the deploy deduplication slot.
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

/// Wake only for a different root request id. Results do not notify.
fn is_new_root_card(roots: &RootSlots, msg: &UpdaterToTun) -> bool {
    let UpdaterToTun::RootCard(card) = msg else {
        return false;
    };
    !matches!(&roots.card, Some(UpdaterToTun::RootCard(last)) if last.request_id == card.request_id)
}

/// Notify all push subscribers. Keep the spawned operation callable
/// and awaitable independently for tests.
#[doc(hidden)]
pub async fn notify_root_card(app: Arc<App>) {
    crate::push::dispatch(
        &app,
        crate::push::NotifyScope::default(),
        &crate::push::PushKind::RootRequested.into(),
    )
    .await;
}

/// Suppress notifications for changed contents of the immediately prior
/// card's request. Consecutive identical replays are suppressed before
/// this check. A fresh daemon has no prior value, so a pending card
/// notifies again. An intervening result also clears this comparison.
fn is_new_card(last_published: Option<&UpdaterToTun>, msg: &UpdaterToTun) -> bool {
    let UpdaterToTun::Card(card) = msg else {
        return false;
    };
    !matches!(last_published, Some(UpdaterToTun::Card(last)) if last.request_id == card.request_id)
}

/// Notify all push subscribers because a deploy affects the server,
/// without session opt-in filtering. Keep the operation awaitable in tests.
#[doc(hidden)]
pub async fn notify_deploy_card(app: Arc<App>) {
    crate::push::dispatch(
        &app,
        crate::push::NotifyScope::default(),
        &crate::push::PushKind::DeployRequested.into(),
    )
    .await;
}

/// The hub assigns sequences to deploy and root card/result frames.
/// Fingerprints use direct delivery instead. Log serialization failures
/// and skip frames that cannot be built.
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

/// The unstored direct answer uses sequence zero, avoiding false gaps. The
/// phone intercepts this kind before its channel cache and matches the echoed
/// nonce, discarding replies without a matching request. The fingerprint is the
/// exact string the operator compares by eye at the desk.
fn fingerprint_frame(fingerprint: &str, nonce: &str) -> Frame {
    // Use the shared type checked by conformance vectors in both languages.
    // Both fields are strings, so JSON serialization cannot fail.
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

/// The filter keeps non-root frames and the newest root request in backlog
/// order. The log retains every root frame since `tunneld` started, so
/// replaying it without this filter would redraw older completed requests on
/// reconnect. The updater has one root slot, so the last root frame identifies
/// the newest request. The phone's persisted completion state decides whether
/// to draw that request after reconnect.
pub(crate) fn newest_root_request_only(frames: Vec<Frame>) -> Vec<Frame> {
    let is_root = |f: &Frame| f.kind == ROOT_CARD || f.kind == ROOT_RESULT;
    let request_id = |f: &Frame| f.body.as_ref().and_then(|b| b.get("request_id")).cloned();
    let Some(newest) = frames.iter().rev().find(|f| is_root(f)).map(request_id) else {
        return frames;
    };
    frames
        .into_iter()
        .filter(|f| !is_root(f) || request_id(f) == newest)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, RecentRefusals};
    use crate::hub::Hub;
    use proto::update::DeployCard;
    use std::collections::HashMap;
    use tokio::sync::Mutex as TokioMutex;

    /// The helper uses a fresh per-app nonce log so tests cannot spend each
    /// other's nonces.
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
            // Exceed `MAX_FRAME_BYTES` even before other serialized fields.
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

    /// Results never notify. A card with the immediately prior card's
    /// request id does not notify again.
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

    /// The test exercises publication-to-push wiring. The fake endpoint and
    /// placeholder VAPID key make the attempt observable as a recorded device
    /// failure.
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

    /// An oversized frame must not enter `last_published` or the channel log.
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

        // Retry the identical dropped value without marking it published.
        // A failed publication must not suppress later attempts for the
        // process's lifetime.
        handle_updater_msg(
            &app,
            oversized_card(),
            &mut last_published,
            &mut RootSlots::default(),
        )
        .await;
        assert!(last_published.is_none());
    }

    /// Pair the oversized case with a successful publication: otherwise
    /// both could pass an implementation that never sets `last_published`.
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

    /// The exhaustive match requires updating samples for new enum variants.
    /// Removing `fingerprint` from `KNOWN_UPDATER_OPS` makes its assertion
    /// fail and would classify fingerprint replies as unknown.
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

    /// The test matches the body shape in the cross-language conformance
    /// vector. Keep `device_id` only in the internal addressed message, not in
    /// the direct frame body.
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

    /// Using one slot for root and deploy messages republishes the deploy
    /// card after an intervening root card. Separate root card/result slots
    /// also suppress replay of a card after its result.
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

    /// Compare complete root results, not only request ids: `Running` and
    /// `Ran` for one request must both publish, while repeated `Running`
    /// replays must not. Mutation checked: comparing request ids alone
    /// drops `Ran`, leaving two frames instead of three.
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

    /// Returning true for a root result from `is_new_root_card` fails this check.
    #[test]
    fn only_a_new_root_card_wakes_a_device() {
        let mut roots = RootSlots::default();
        assert!(is_new_root_card(&roots, &root_card("a")));
        assert!(!is_new_root_card(&roots, &root_result("a")));
        roots.card = Some(root_card("a"));
        assert!(!is_new_root_card(&roots, &root_card("a")));
        assert!(is_new_root_card(&roots, &root_card("b")));
    }

    #[test]
    fn a_root_response_with_no_updater_is_answered_with_a_refused_result() {
        let frame = no_updater_root_refusal_frame(&serde_json::json!({"request_id": "root-1"}));
        assert_eq!(frame.kind, proto::update::ROOT_RESULT);
        let result: proto::update::RootResult =
            serde_json::from_value(frame.body.unwrap()).unwrap();
        assert_eq!(result.request_id, "root-1");
        assert_eq!(result.outcome, proto::update::RootOutcome::Refused);
    }

    fn root_frame(kind: &str, request_id: &str, seq: u64) -> Frame {
        Frame {
            seq,
            kind: kind.into(),
            ..frame_on_update(serde_json::json!({"request_id": request_id}))
        }
    }

    fn frame_on_update(body: serde_json::Value) -> Frame {
        Frame {
            v: PROTO_V,
            channel: UPDATE.to_string(),
            model_id: None,
            seq: 0,
            ts: 0,
            kind: DEPLOY_CARD.to_string(),
            content_type: "application/json".to_string(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        }
    }

    fn finished(request_id: &str, first_seq: u64) -> Vec<Frame> {
        vec![
            root_frame(ROOT_CARD, request_id, first_seq),
            root_frame(ROOT_RESULT, request_id, first_seq + 1),
            root_frame(ROOT_RESULT, request_id, first_seq + 2),
        ]
    }

    fn shape(frames: &[Frame]) -> Vec<(u64, String)> {
        frames.iter().map(|f| (f.seq, f.kind.clone())).collect()
    }

    #[test]
    fn root_replay_three_finished_requests_keep_only_the_newest() {
        let mut frames = finished("r1", 1);
        frames.push(Frame {
            seq: 4,
            ..frame_on_update(serde_json::json!({"request_id": "d1"}))
        });
        frames.extend(finished("r2", 5));
        frames.extend(finished("r3", 8));
        let kept = newest_root_request_only(frames);
        assert_eq!(
            shape(&kept),
            vec![
                (4, DEPLOY_CARD.to_string()),
                (8, ROOT_CARD.to_string()),
                (9, ROOT_RESULT.to_string()),
                (10, ROOT_RESULT.to_string()),
            ]
        );
        assert!(kept
            .iter()
            .filter(|f| f.kind != DEPLOY_CARD)
            .all(|f| f.body.as_ref().unwrap()["request_id"] == "r3"));
    }

    #[test]
    fn root_replay_a_pending_newest_card_survives() {
        let mut frames = finished("r1", 1);
        frames.push(root_frame(ROOT_CARD, "r2", 4));
        let kept = newest_root_request_only(frames);
        assert_eq!(shape(&kept), vec![(4, ROOT_CARD.to_string())]);
        assert_eq!(kept[0].body.as_ref().unwrap()["request_id"], "r2");
    }

    #[test]
    fn root_replay_no_root_frames_is_unchanged() {
        let frames = vec![
            Frame {
                seq: 1,
                ..frame_on_update(serde_json::json!({"request_id": "d1"}))
            },
            Frame {
                seq: 2,
                kind: DEPLOY_RESULT.into(),
                ..frame_on_update(serde_json::json!({"request_id": "d1"}))
            },
        ];
        let kept = newest_root_request_only(frames.clone());
        assert_eq!(shape(&kept), shape(&frames));
    }
}

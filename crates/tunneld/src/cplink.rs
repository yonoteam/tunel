use crate::app::App;
use proto::link::{CpToTun, TunToCp};
use proto::payload::ServerPayload as _;
use proto::update::UPDATE;
use proto::wire::ServerMsg;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// The writer drops serialization failures because retries cannot fix them. It
/// returns write failures so the caller retains the message for reconnection.
async fn write_cp_msg(
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    msg: &TunToCp,
) -> Result<(), ()> {
    let Ok(mut line) = serde_json::to_string(msg) else {
        return Ok(());
    };
    line.push('\n');
    write_half.write_all(line.as_bytes()).await.map_err(|_| ())
}

pub async fn run_unix(
    app: Arc<App>,
    listener: tokio::net::UnixListener,
    mut cp_rx: mpsc::Receiver<TunToCp>,
    peer_check: Option<String>,
    cgroup_reader: impl Fn(i32) -> std::io::Result<String>,
) {
    // Retain failed writes and retry before dequeuing new messages,
    // preserving delivery order across control-plane restarts.
    let mut pending: Option<TunToCp> = None;
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };

        // Check the peer before consuming `pending` so a refused connection
        // cannot discard a message reserved for the control plane.
        if let Some(unit) = peer_check.as_deref() {
            match peer_cred(&stream) {
                Ok(cred) => {
                    if let Err(reason) = check_cp_peer(cred.pid, unit, &cgroup_reader) {
                        note_cp_link_refusal(&app);
                        tracing::error!(
                            pid = cred.pid,
                            uid = cred.uid,
                            reason = %reason,
                            "refused a connection on the control-plane socket"
                        );
                        continue;
                    }
                }
                Err(err) => {
                    note_cp_link_refusal(&app);
                    tracing::error!(
                        error = %err,
                        "could not read the peer credentials of a connection on the \
                         control-plane socket; refused"
                    );
                    continue;
                }
            }
        }

        tracing::info!("control plane connected");
        let (read_half, mut write_half) = stream.into_split();

        if let Some(msg) = pending.take() {
            if write_cp_msg(&mut write_half, &msg).await.is_err() {
                pending = Some(msg);
                continue; // still can't write; wait for another connection
            }
        }

        let mut lines = BufReader::new(read_half).lines();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    match line {
                        Ok(Some(l)) => {
                            match serde_json::from_str::<CpToTun>(&l) {
                                Ok(msg) => handle_cp(&app, msg).await,
                                Err(e) => tracing::warn!(error = %e, "bad cp line"),
                            }
                        }
                        _ => break, // cp disconnected; go back to accept
                    }
                }
                out = cp_rx.recv() => {
                    let Some(msg) = out else { return };
                    if write_cp_msg(&mut write_half, &msg).await.is_err() {
                        pending = Some(msg);
                        break;
                    }
                }
            }
        }
        tracing::warn!("control plane disconnected");
    }
}

/// Only `cardlink`, connected to the root updater on a resident-inaccessible
/// socket, may publish `update` frames. Refuse them on the control link.
fn is_update_channel(channel: &str) -> bool {
    channel == UPDATE
}

/// The function counts message and peer-check refusals for tests and
/// operational readers. Callers also log errors because rejected control-link
/// traffic may indicate forgery or a protocol violation. See
/// [`App::cp_link_refusals`] for the limits of operator visibility.
fn note_cp_link_refusal(app: &Arc<App>) {
    app.cp_link_refusals
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The handler requires outer and frame channels to agree, then refuses
/// `update`. The hub and phone route by the frame's channel, so checking only
/// the outer field would allow a forged frame onto the updater channel. The
/// control plane's `outbox::publish` normally sets both fields equal.
async fn handle_cp(app: &Arc<App>, msg: CpToTun) {
    match msg {
        CpToTun::Deliver { channel, frame } => {
            if channel != frame.channel {
                note_cp_link_refusal(app);
                tracing::error!(
                    claimed = %channel,
                    actual = %frame.channel,
                    "refused a Deliver whose outer channel did not match the channel of the \
                     frame it carried"
                );
                return;
            }
            if is_update_channel(&channel) || is_update_channel(&frame.channel) {
                note_cp_link_refusal(app);
                tracing::error!(
                    channel,
                    "refused a deploy-channel frame arriving on the control-plane link"
                );
                return;
            }
            // Use the activity map to remove notification opt-ins for absent
            // residents. Extract ids before ingestion consumes the frame, and keep
            // registry work outside the hub lock used by live streams.
            //
            // The control plane publishes changed maps only, and `prune_notify`
            // writes only when removing an id. Log registry failures without
            // dropping the map or hiding the resident list from every phone.
            let live: Option<std::collections::BTreeSet<String>> = (frame.kind
                == proto::payload::MODELS)
                .then(|| proto::payload::Activity::from_frame(&frame).ok())
                .flatten()
                .map(|a| a.models.into_iter().map(|row| row.id).collect());
            app.hub.lock().await.ingest(frame);
            if let Some(live) = live {
                let _guard = app.registry_lock.lock().await;
                match crate::registry::Registry::load_or_create(&app.registry_path)
                    .and_then(|mut reg| reg.prune_notify(&live))
                {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(
                        removed = n,
                        "dropped notification opt-ins for residents that no longer exist"
                    ),
                    Err(e) => tracing::warn!(error = %e, "failed to prune notification opt-ins"),
                }
            }
        }
        CpToTun::History {
            device_id,
            channel,
            frames,
            ask,
        } => {
            if frames.iter().any(|f| f.channel != channel) {
                note_cp_link_refusal(app);
                tracing::error!(
                    claimed = %channel,
                    %device_id,
                    "refused a History reply whose frames did not all carry the channel it \
                     claimed"
                );
                return;
            }
            if is_update_channel(&channel) || frames.iter().any(|f| is_update_channel(&f.channel)) {
                note_cp_link_refusal(app);
                tracing::error!(
                    channel,
                    %device_id,
                    "refused a deploy-channel history reply arriving on the control-plane link"
                );
                return;
            }
            // Do not let a slow or full device queue block all control-link processing.
            let Some(tx) = answer_route(app, &device_id, ask).await else {
                tracing::info!(%device_id, ask, channel, "answer found no connection; dropped");
                return;
            };
            if tx.try_send(ServerMsg::History { channel, frames }).is_err() {
                tracing::warn!(%device_id, "direct channel full or closed; dropping History");
            }
        }
        CpToTun::Tail {
            device_id,
            channel,
            frames,
            missing_from,
            missing_to,
            ask,
        } => {
            if frames.iter().any(|f| f.channel != channel) {
                note_cp_link_refusal(app);
                tracing::error!(
                    claimed = %channel,
                    %device_id,
                    "refused a Tail reply whose frames did not all carry the channel it claimed"
                );
                return;
            }
            if is_update_channel(&channel) || frames.iter().any(|f| is_update_channel(&f.channel)) {
                note_cp_link_refusal(app);
                tracing::error!(
                    channel,
                    %device_id,
                    "refused a deploy-channel tail reply arriving on the control-plane link"
                );
                return;
            }
            let tx = if ask != 0 {
                let Some(asker) = app.answers.take_ask(&device_id, ask).await else {
                    tracing::info!(%device_id, ask, channel, "answer found no connection; dropped");
                    return;
                };
                tracing::info!(
                    %device_id,
                    channel,
                    conn = asker.conn,
                    ask,
                    frames = frames.len(),
                    elapsed_ms = asker.asked_at.elapsed().as_millis() as u64,
                    "tail answer relayed"
                );
                asker.tx
            } else {
                let Some(tx) = app.direct.lock().await.get(&device_id).cloned() else {
                    tracing::info!(%device_id, ask, channel, "answer found no connection; dropped");
                    return;
                };
                tracing::info!(%device_id, channel, ask, frames = frames.len(), "tail answer relayed");
                tx
            };
            // A tail spans many messages. Relay in a separate task so awaiting a
            // slow phone cannot block other devices' control-plane traffic.
            tokio::spawn(relay_tail(tx, channel, frames, missing_from, missing_to));
        }
        CpToTun::Direct { device_id, frame } => {
            // The frame channel is the only channel field on `Direct`.
            if is_update_channel(&frame.channel) {
                note_cp_link_refusal(app);
                tracing::error!(
                    %device_id,
                    channel = %frame.channel,
                    "refused a deploy-channel direct answer arriving on the control-plane link"
                );
                return;
            }
            deliver_direct(
                &app.direct,
                &app.dictation_direct,
                &app.answers,
                &device_id,
                frame,
            )
            .await;
        }
        CpToTun::PreviewMinted {
            device_id,
            model_id,
            token,
            kind,
            nonce,
            native,
        } => {
            // Build the frame here on a fixed channel. This message cannot name
            // `update`, so it needs no channel-forgery check.
            let Some(frame) =
                preview_ready_frame(&model_id, &token, &kind, nonce.as_deref(), native)
            else {
                note_cp_link_refusal(app);
                tracing::error!(
                    %device_id,
                    %model_id,
                    %kind,
                    "refused a minted preview that named no token or a kind other than pdf; \
                     the phone could not use it"
                );
                return;
            };
            deliver_direct(
                &app.direct,
                &app.dictation_direct,
                &app.answers,
                &device_id,
                frame,
            )
            .await;
        }
        // Bind the public relay before sending its origin to the phone.
        CpToTun::AppReady {
            device_id,
            conn,
            nonce,
            model_id,
            path,
            name,
            port,
            started,
        } => {
            let Some(origin) = proto::app::app_origin(&app.tunel_origin, port) else {
                note_cp_link_refusal(app);
                tracing::error!(%device_id, port, "refused an app_ready: this daemon's origin names no host");
                return;
            };
            if let Err(reason) = app.relays.ensure(port).await {
                // Tell the control plane to stop the unreachable app and return a
                // refusal to the phone. Use `try_send`: this loop also drains `cp_rx`,
                // so awaiting room in that queue would deadlock.
                if app
                    .cp_tx
                    .try_send(TunToCp::AppRelayFailed { port, reason })
                    .is_err()
                {
                    tracing::warn!(
                        port,
                        "control-plane channel full or closed; dropping AppRelayFailed"
                    );
                }
                let body = proto::payload::AppRefused {
                    model_id: model_id.clone(),
                    path,
                    reason,
                    detail: None,
                    nonce: nonce.clone(),
                };
                send_to_opener(
                    app,
                    &device_id,
                    conn,
                    nonce,
                    &model_id,
                    proto::payload::APP_REFUSED,
                    body,
                )
                .await;
                return;
            }
            let body = proto::payload::AppReady {
                model_id: model_id.clone(),
                path,
                name,
                origin,
                started,
                nonce: nonce.clone(),
            };
            send_to_opener(
                app,
                &device_id,
                conn,
                nonce,
                &model_id,
                proto::payload::APP_READY,
                body,
            )
            .await;
        }
        CpToTun::AppRefused {
            device_id,
            conn,
            nonce,
            model_id,
            path,
            reason,
            detail,
        } => {
            let body = proto::payload::AppRefused {
                model_id: model_id.clone(),
                path,
                reason,
                detail,
                nonce: nonce.clone(),
            };
            send_to_opener(
                app,
                &device_id,
                conn,
                nonce,
                &model_id,
                proto::payload::APP_REFUSED,
                body,
            )
            .await;
        }
        CpToTun::AppStopped { port } => app.relays.release(port),
        CpToTun::Notify {
            device_id,
            model_id,
            kind,
        } => {
            // No channel-forgery check is needed: `Notify` has no channel field.
            tokio::spawn(notify_from_cp(app.clone(), device_id, model_id, kind));
        }
    }
}

/// Route by the opening nonce and require the control plane's connection
/// id to match. Drop missing routes rather than send to the device's
/// newest connection, which may have no pending open.
async fn send_to_opener<B: proto::payload::ServerPayload>(
    app: &Arc<App>,
    device_id: &str,
    conn: u64,
    nonce: Option<String>,
    model_id: &str,
    kind: &str,
    body: B,
) {
    let asker = match &nonce {
        Some(nonce) => app.answers.take_nonce(device_id, nonce).await,
        None => None,
    };
    let Some(asker) = asker else {
        tracing::info!(%device_id, conn, kind, "app answer found no connection; dropped");
        return;
    };
    if asker.conn != conn {
        tracing::warn!(%device_id, conn, asker = asker.conn, kind, "app answer named another connection; dropped");
        return;
    }
    let frame = proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: "control".to_string(),
        model_id: (!model_id.is_empty()).then(|| model_id.to_string()),
        seq: 0,
        ts: proto::frame::now_ms(),
        kind: kind.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    };
    if asker.tx.try_send(ServerMsg::Frame { frame }).is_err() {
        tracing::warn!(%device_id, conn, kind, "direct channel full or closed; dropping app answer");
    }
}

/// Read process credentials from the kernel with `SO_PEERCRED`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerCred {
    pub(crate) pid: i32,
    uid: u32,
}

/// This system account cannot query the operator's user manager, unlike
/// the control plane authenticating a resident adapter. That manager is
/// also under the operator UID's control. Use kernel peer credentials
/// and `/proc/<pid>/cgroup` instead of manager-reported identity.
/// Log the uid on refusal, but enforce cgroup membership rather than uid.
pub(crate) fn peer_cred(stream: &tokio::net::UnixStream) -> std::io::Result<PeerCred> {
    use std::os::unix::io::AsRawFd as _;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is owned by `stream` and outlives the call, and
    // the buffer is a `ucred` of exactly the length passed alongside it.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if cred.pid <= 0 {
        return Err(std::io::Error::other(
            "the kernel reported no pid for the peer of a connection",
        ));
    }
    Ok(PeerCred {
        pid: cred.pid,
        uid: cred.uid,
    })
}

/// The parser matches a whole slash-separated segment of each cgroup path. The
/// daemons intentionally run under separate system accounts. Copy
/// `tunel_cp::launcher::cgroup_names_unit` here to avoid coupling this crate to
/// the whole control-plane crate for this small parser. Fix drift by
/// resynchronizing the copy rather than adding that dependency.
fn cgroup_names_unit(cgroup: &str, unit: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        path.split('/').any(|segment| segment == unit)
    })
}

/// Read the peer's cgroup through the injected reader and require the
/// configured unit as a whole path segment. Tests can use the real
/// `SO_PEERCRED` pid with a synthetic cgroup.
///
/// Substring matching would accept `resident-tunel-cp.service-x.service`
/// for `tunel-cp.service`. Reject an empty unit too, since it matches the
/// leading empty segment of absolute paths. Config deserialization also
/// rejects it, but direct callers need the same protection.
///
/// Unit membership is not a security boundary against the operator UID.
/// A resident can stop the real control plane and launch its own
/// `tunel-cp.service` through the user manager. This check requires that
/// active replacement rather than merely opening a socket. The dedicated
/// resident host is the trust domain.
///
/// The check also does not sample process start time, so it cannot detect
/// pid reuse between accept and the cgroup read. Resident adapter checks
/// in `verify_resident_peer` do sample start time. Here, replacing a pid
/// with a process in the required unit remains within the same accepted
/// operator-UID control limitation.
pub(crate) fn check_cp_peer(
    pid: i32,
    unit: &str,
    cgroup_reader: &impl Fn(i32) -> std::io::Result<String>,
) -> Result<(), String> {
    if unit.is_empty() {
        return Err("the configured unit is empty, which would match every peer".to_string());
    }
    let cgroup =
        cgroup_reader(pid).map_err(|err| format!("could not read pid {pid}'s cgroup: {err}"))?;
    if cgroup_names_unit(&cgroup, unit) {
        Ok(())
    } else {
        Err(format!(
            "pid {pid}'s cgroup does not name {unit} as a whole segment (it is in {cgroup:?})"
        ))
    }
}

pub fn read_proc_cgroup(pid: i32) -> std::io::Result<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
}

/// Send the omitted-range marker, frames and finally `TailComplete`,
/// even for an empty tail. Without completion, an empty answer is
/// indistinguishable from no answer.
///
/// Use `ServerMsg::Frame`, not `History`: the phone treats history's
/// highest sequence as filling a requested gap. A tail contains newest
/// records and must not mark missing older records as filled.
///
/// Await queue capacity on this separate relay task. A tail exceeding
/// the direct queue's capacity would otherwise silently lose frames.
/// Stop when the device's channel closes. Keep this function callable
/// and awaitable independently for tests.
#[doc(hidden)]
pub async fn relay_tail(
    tx: mpsc::Sender<ServerMsg>,
    channel: String,
    frames: Vec<proto::frame::Frame>,
    missing_from: u64,
    missing_to: u64,
) {
    // Send the precise store gap before records. The app retains the last
    // marker per channel and may infer a coarser gap from the first frame,
    // without knowing the channel's actual starting sequence.
    if missing_from > 0
        && missing_to >= missing_from
        && tx
            .send(ServerMsg::ReplayGap {
                channel: channel.clone(),
                missing_from,
                missing_to,
            })
            .await
            .is_err()
    {
        return;
    }
    for frame in frames {
        if tx.send(ServerMsg::Frame { frame }).await.is_err() {
            return;
        }
    }
    let _ = tx.send(ServerMsg::TailComplete { channel }).await;
}

/// Route named asks to the requesting connection. If that route is gone,
/// drop the reply instead of sending to another connection of the device.
/// Only legacy replies without an ask use the device's newest connection.
async fn answer_route(app: &App, device_id: &str, ask: u64) -> Option<mpsc::Sender<ServerMsg>> {
    if ask != 0 {
        return app
            .answers
            .take_ask(device_id, ask)
            .await
            .map(|asker| asker.tx);
    }
    // Release the direct-map lock before any send so a slow client cannot
    // block access to the other routes.
    app.direct.lock().await.get(device_id).cloned()
}

/// The function keeps direct answers out of stored traces and broadcasts.
/// Dictation results require the exact request connection and never fall back
/// to another tab. Usage replies reach all waiting connections. Nonce answers
/// reach their requester. For `request_refused`, prefer the separate refusal
/// route recorded even for published commands.
///
/// Use `try_send` for these single, re-requestable replies so a full
/// phone queue cannot stall other control-link traffic. Unrouted
/// non-dictation replies, including legacy nonce-less answers, use the
/// device's newest connection.
///
/// Accept maps rather than `App` so tests can check routing isolation
/// with several devices without starting a daemon.
#[doc(hidden)]
pub async fn deliver_direct(
    direct: &tokio::sync::Mutex<std::collections::HashMap<String, mpsc::Sender<ServerMsg>>>,
    dictation_direct: &tokio::sync::Mutex<
        std::collections::HashMap<(String, String), mpsc::Sender<ServerMsg>>,
    >,
    answers: &crate::answers::AnswerRoutes,
    device_id: &str,
    frame: proto::frame::Frame,
) {
    let dictation_terminal = matches!(
        frame.kind.as_str(),
        proto::dictation::DICTATION_FINAL | proto::dictation::DICTATION_FAILED
    );
    let dictation_result = matches!(
        frame.kind.as_str(),
        proto::dictation::DICTATION_PARTIAL
            | proto::dictation::DICTATION_FINAL
            | proto::dictation::DICTATION_FAILED
    );
    if dictation_result {
        let Some(request_id) = frame
            .body
            .as_ref()
            .and_then(|body| body.get("request_id"))
            .and_then(serde_json::Value::as_str)
        else {
            tracing::warn!(%device_id, "dictation result had no request id; dropping frame");
            return;
        };
        let key = (device_id.to_string(), request_id.to_string());
        let tx = {
            let mut routes = dictation_direct.lock().await;
            if dictation_terminal {
                routes.remove(&key)
            } else {
                routes.get(&key).cloned()
            }
        };
        if let Some(tx) = tx {
            if tx.try_send(ServerMsg::Frame { frame }).is_err() {
                tracing::warn!(%device_id, "dictation connection full or closed; dropping frame");
            }
        }
        // Another tab has no matching dictation request and would discard the result.
        return;
    }
    if frame.kind == proto::payload::USAGE_LIMITS {
        let waiting = answers.take_usage(device_id).await;
        if !waiting.is_empty() {
            for asker in waiting {
                if asker
                    .tx
                    .try_send(ServerMsg::Frame {
                        frame: frame.clone(),
                    })
                    .is_err()
                {
                    tracing::warn!(%device_id, conn = asker.conn, "direct channel full or closed; dropping frame");
                }
            }
            return;
        }
    }
    let nonce = crate::answers::nonce_of(&frame);
    // Consult refusal routes only for `request_refused`, so another kind
    // sharing the nonce cannot consume or redirect that route.
    let refused_to = match &nonce {
        Some(nonce) if frame.kind == proto::payload::REQUEST_REFUSED => {
            answers.take_refusal(device_id, nonce).await.map(|a| a.tx)
        }
        _ => None,
    };
    let routed = match (refused_to, &nonce) {
        (Some(tx), _) => Some(tx),
        (None, Some(nonce)) => answers.take_nonce(device_id, nonce).await.map(|a| a.tx),
        (None, None) => None,
    };
    // Release the direct-map lock before sending to avoid blocking other routes.
    let tx = match routed {
        Some(tx) => Some(tx),
        None => direct.lock().await.get(device_id).cloned(),
    };
    let Some(tx) = tx else {
        tracing::info!(
            %device_id,
            nonce = nonce.as_deref().unwrap_or(""),
            kind = %frame.kind,
            "answer found no connection; dropped"
        );
        return;
    };
    if tx.try_send(ServerMsg::Frame { frame }).is_err() {
        tracing::warn!(%device_id, "direct channel full or closed; dropping frame");
    }
}

/// The frame uses sequence zero because direct answers occupy no log position.
/// A positive placeholder could create a false gap above the channel's real
/// high-water mark.
///
/// Delegate validation to `PreviewReady`: an empty token produces an
/// unusable URL, and non-PDF kinds are not served or accepted by the
/// phone. Refuse to build the frame rather than sending an unusable one.
fn preview_ready_frame(
    model_id: &str,
    token: &str,
    kind: &str,
    nonce: Option<&str>,
    native: Option<proto::payload::NativeFileMetadata>,
) -> Option<proto::frame::Frame> {
    use proto::payload::ServerPayload as _;

    let body = proto::payload::PreviewReady {
        model_id: model_id.to_string(),
        native,
        token: token.to_string(),
        kind: kind.to_string(),
        nonce: nonce.map(str::to_string),
    };
    body.check().ok()?;
    Some(proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: "control".to_string(),
        model_id: (!model_id.is_empty()).then(|| model_id.to_string()),
        seq: 0,
        ts: proto::frame::now_ms(),
        kind: proto::payload::PREVIEW_READY.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    })
}

/// Map the same-typed device and model ids into named `NotifyScope`
/// fields at one testable, awaitable call boundary. Swapping these ids
/// would route the notification incorrectly without a type error.
#[doc(hidden)]
pub async fn notify_from_cp(
    app: Arc<App>,
    device_id: Option<String>,
    model_id: Option<String>,
    kind: proto::push::NotifyKind,
) {
    crate::push::dispatch(
        &app,
        crate::push::NotifyScope {
            device_id,
            model_id,
        },
        &kind,
    )
    .await;
}

#[cfg(test)]
mod tests;

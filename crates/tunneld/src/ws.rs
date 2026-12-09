use crate::app::{App, ServeState, Shutdown};
use crate::registry::{Device, Registry, RegistryError};
use crate::session::{Effect, SessionState};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use futures_util::FutureExt;
use proto::frame::PROTO_V;
use proto::identity::verify_pop;
use proto::noise::{Handshake, Session};
use proto::payload::{
    DeviceList, DeviceRow, RenameRefusal, RenameRefused, RevokeAck, ServerPayload,
};
use proto::wire::{ClientMsg, Hello, PairPayload, PairRefusal, PairRequestPayload, ServerMsg};
use std::sync::Arc;
use tokio::sync::mpsc;

fn poll_decision_once<F: std::future::Future>(job: std::pin::Pin<&mut F>) -> Option<F::Output> {
    // Reach the FIFO gate even when the reader has spent its cooperative budget.
    // Only this borrowed poll is unconstrained; pending jobs run cooperatively.
    tokio::task::unconstrained(job).now_or_never()
}

pub async fn ws_handler(
    State(state): State<ServeState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = connection(socket, state.app, state.shutdown, peer.ip()).await {
            tracing::info!(error = %e, "connection ended");
        }
    })
}

/// The function exposes address recording for direct tests with a real tunnel
/// address. Local stacks connect over loopback, which `note_seen` ignores, so
/// an end-to-end assertion of no write would also pass with this call removed.
pub fn note_connection(
    registry_path: &std::path::Path,
    device_id: &str,
    ip: std::net::IpAddr,
    subnet_base: &str,
    now_ms: u64,
) -> anyhow::Result<()> {
    let mut reg = Registry::load_or_create(registry_path)?;
    reg.note_seen(device_id, ip, now_ms, subnet_base)
}

/// Assign synthetic addresses for local test stacks, since real address
/// recording excludes their shared loopback source. Without this seam,
/// revocation stories could exercise only the desk-instruction branch.
/// The config seam is available in ordinary walkthrough builds.
///
/// Keep an existing address. For an unassigned record, allocate the
/// lowest free host from 2, matching real interface allocation. Removing
/// a device frees its address for the next assignment without moving
/// survivors. List-position numbering would create shared-address
/// collisions that the revocation guard refuses.
///
/// Unconnected seeded records retain no address so tests can represent
/// a device that cannot be revoked from the phone.
pub fn note_test_connection(
    registry_path: &std::path::Path,
    device_id: &str,
    base: &str,
    subnet_base: &str,
    now_ms: u64,
) -> anyhow::Result<()> {
    let mut reg = Registry::load_or_create(registry_path)?;
    if reg.device(device_id).is_some_and(|d| d.last_ip.is_some()) {
        return Ok(());
    }
    // Accept bases with or without a trailing dot so either config spelling
    // can produce a revocable test device.
    let prefix = match base.strip_suffix('.') {
        Some(head) => format!("{head}."),
        None => format!("{base}."),
    };
    let Some(host) = next_free_test_host(reg.devices(), &prefix) else {
        anyhow::bail!("no free host left under {prefix}0/24");
    };
    let ip: std::net::IpAddr = format!("{prefix}{host}").parse()?;
    reg.note_seen(device_id, ip, now_ms, subnet_base)
}

/// Reserve `.1` for the server: `note_seen` refuses that address, so
/// assigning it would silently leave the record without a revocable peer.
fn next_free_test_host(devices: &[Device], prefix: &str) -> Option<u8> {
    let used: std::collections::HashSet<u8> = devices
        .iter()
        .filter_map(|d| d.last_ip.as_deref())
        .filter_map(|ip| ip.strip_prefix(prefix))
        .filter_map(|host| host.parse::<u8>().ok())
        .collect();
    (2u8..=254).find(|host| !used.contains(host))
}

/// Listings and acknowledgements are per-connection answers from daemon
/// state, stored nowhere and assigned no channel-log sequence.
const CONTROL: &str = "control";

/// The kind name is shared with its body type to prevent publisher/parser
/// drift.
const DEVICE_LIST: &str = proto::payload::DEVICE_LIST;

const REVOKE_ACK: &str = proto::payload::REVOKE_ACK;

/// The fingerprint length matches the one the desk `devices` and `revoke`
/// commands use. Human comparison requires both visible values, not a search
/// over shorter attacker-chosen prefixes.
const FINGERPRINT_HEX: usize = 16;

/// The frame uses the shared `DeviceRow` shape checked by the phone's
/// conformance vectors. The daemon computes server capabilities here rather
/// than inferring them from phone-local state.
///
/// The asking device must come from the Noise session, not the body.
/// It determines `this_one`, which suppresses self-revocation. The app
/// must use this server-supplied flag instead of its own id comparison.
fn device_list_frame(devices: &[Device], asking: &str) -> proto::frame::Frame {
    let devices: Vec<DeviceRow> = devices
        .iter()
        .map(|d| {
            let this_one = d.device_id == asking;
            let revocable = d.last_ip.is_some() && !this_one;
            let fingerprint: String = d.sign_pub.chars().take(FINGERPRINT_HEX).collect();
            DeviceRow {
                note: (!revocable && !this_one)
                    .then(|| format!("remove at the desk: tunneld revoke {fingerprint}")),
                device_id: d.device_id.clone(),
                name: d.name.clone(),
                fingerprint,
                enrolled_at: d.enrolled_at,
                this_one,
                revocable,
                last_seen_at: d.last_seen_at,
            }
        })
        .collect();
    control_frame(DEVICE_LIST, DeviceList { devices }.to_body())
}

fn rename_refused_frame(reason: RenameRefusal) -> proto::frame::Frame {
    control_frame(
        proto::payload::RENAME_REFUSED,
        RenameRefused { reason }.to_body(),
    )
}

/// The acknowledgement always includes the signed nonce so the phone can
/// resolve its pending revocation. It reports success only when all steps
/// completed, including the case where the peer was already absent.
fn revoke_ack_frame(
    nonce: &str,
    target: &str,
    outcome: &crate::revoke::RevokeOutcome,
) -> proto::frame::Frame {
    use crate::revoke::RevokeOutcome;
    let (ok, reason) = match outcome {
        RevokeOutcome::Ok { .. } => (true, None),
        RevokeOutcome::Refused(word) => (false, Some((*word).to_string())),
        // Preserve helper reasons separately: tunnel failures need different
        // remedies from this daemon's admission failures.
        RevokeOutcome::HelperSaid(said) => (false, Some(said.clone())),
        // Do not report success when the peer is absent but its registry
        // identity remains.
        RevokeOutcome::IdentityNotRemoved { .. } => (
            false,
            Some(crate::revoke::REFUSED_IDENTITY_NOT_REMOVED.to_string()),
        ),
    };
    control_frame(
        REVOKE_ACK,
        RevokeAck {
            nonce: nonce.to_string(),
            device_id: target.to_string(),
            ok,
            reason,
        }
        .to_body(),
    )
}

/// The frame uses sequence zero for unstored direct answers. A larger
/// placeholder would make the app infer a backlog gap that does not exist.
fn control_frame(kind: &str, body: serde_json::Value) -> proto::frame::Frame {
    proto::frame::Frame::unsequenced(CONTROL, kind, None, Some(body))
}

async fn next_binary(socket: &mut WebSocket) -> anyhow::Result<Vec<u8>> {
    while let Some(msg) = socket.recv().await {
        match msg? {
            Message::Binary(b) => return Ok(b),
            Message::Close(_) => anyhow::bail!("closed mid-handshake"),
            _ => continue,
        }
    }
    anyhow::bail!("closed mid-handshake")
}

async fn send_encrypted(
    socket: &mut WebSocket,
    session: &mut Session,
    msg: &ServerMsg,
) -> anyhow::Result<()> {
    let ct = session.encrypt(&serde_json::to_vec(msg)?)?;
    socket.send(Message::Binary(ct)).await?;
    Ok(())
}

/// The refusal includes client and server versions so the operator can
/// distinguish a stale app from a server whose deploy did not complete.
fn version_refusal(client_v: u16) -> String {
    format!(
        "This app is out of date and the server will not talk to it. \
         Force-close it and open it again to get the current version. \
         server v{PROTO_V} · this app v{client_v}"
    )
}

/// The function uses the legacy-readable `ServerMsg::Error` shape after
/// completing Noise. Sending this diagnostic before authentication would expose
/// a version oracle to any socket opener.
async fn refuse_version(
    socket: &mut WebSocket,
    session: &mut Session,
    client_v: u16,
) -> anyhow::Result<()> {
    send_encrypted(
        socket,
        session,
        &ServerMsg::Error {
            message: version_refusal(client_v),
        },
    )
    .await?;
    // Send Close so the app does not retain a socket that will never
    // answer and wait for its own timeout before reconnecting.
    let _ = socket.send(Message::Close(None)).await;
    Ok(())
}

enum Handshaken {
    Ready(Device, Session),
    /// Wait for operator approval outside the handshake timeout after
    /// proving key possession.
    Awaiting(Session, crate::pairing_session::Ticket),
}

async fn handshake(
    socket: &mut WebSocket,
    app: &App,
    peer_ip: std::net::IpAddr,
) -> anyhow::Result<Handshaken> {
    let hello: Hello = match socket.recv().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str(&t)?,
        other => anyhow::bail!("expected hello, got {other:?}"),
    };
    // Accept exactly this protocol version. Both older and newer clients
    // receive the same update diagnostic because this daemon serves the app.
    let client_v = hello.version();
    let version_ok = client_v == PROTO_V;
    match hello {
        Hello::Pair { .. } => {
            let mut hs = Handshake::xx_responder(&app.keys.noise_priv)?;
            let m1 = next_binary(socket).await?;
            hs.read_payload(&m1)?;
            socket.send(Message::Binary(hs.write_payload(&[])?)).await?;
            // Bind proof of possession to the handshake hash after message 2.
            let bind_hash = hs.handshake_hash();
            let m3 = next_binary(socket).await?;
            let payload_bytes = hs.read_payload(&m3)?;
            let payload: PairPayload = serde_json::from_slice(&payload_bytes)
                .map_err(|e| anyhow::anyhow!("malformed pair payload: {e}"))?;
            // Verify possession before redeeming the token so a forged proof
            // cannot consume it.
            if !verify_pop(&payload.sign_pub, &bind_hash, &payload.pop) {
                anyhow::bail!("proof-of-possession verification failed");
            }
            // Check version after possession proof, limiting diagnostics to proven
            // keys, but before token redemption so a refused client can retry
            // without consuming the token or leaving a partial enrolment.
            if !version_ok {
                let mut session = hs.into_session()?;
                refuse_version(socket, &mut session, client_v).await?;
                anyhow::bail!("refused pairing from protocol version {client_v}");
            }
            // Serialize token redemption and enrolment under the registry lock.
            // Reload on each pairing because desk `issue-token` writes the file
            // from another process.
            //
            // Compute an owned device result and release both registry locks
            // before network sends. A stalled phone must not block other pairings
            // or push-subscription writes.
            let device = {
                let _guard = app.registry_lock.lock().await;
                let mut reg = Registry::load_or_create(&app.registry_path)?;
                reg.redeem_token(&payload.token)?;
                let remote = hs
                    .remote_static()
                    .ok_or_else(|| anyhow::anyhow!("no client static"))?;
                reg.enroll(&payload.name, &remote, &payload.sign_pub)?
            };
            let mut session = hs.into_session()?;
            send_encrypted(
                socket,
                &mut session,
                &ServerMsg::Paired {
                    device_id: device.device_id.clone(),
                },
            )
            .await?;
            tracing::info!(device = %device.device_id, name = %device.name, "paired");
            Ok(Handshaken::Ready(device, session))
        }
        Hello::PairRequest { .. } => {
            // Bind the request to the session generation at hello. A connection
            // begun before a session or during an older one must not enter a
            // newly opened session.
            let arrived_in = app.pairing.generation(std::time::Instant::now());
            let mut hs = Handshake::xx_responder(&app.keys.noise_priv)?;
            let m1 = next_binary(socket).await?;
            hs.read_payload(&m1)?;
            socket.send(Message::Binary(hs.write_payload(&[])?)).await?;
            let bind_hash = hs.handshake_hash();
            let m3 = next_binary(socket).await?;
            let payload_bytes = hs.read_payload(&m3)?;
            let payload: PairRequestPayload = serde_json::from_slice(&payload_bytes)
                .map_err(|e| anyhow::anyhow!("malformed pair request payload: {e}"))?;
            // Verify key possession before admitting a request or counting it
            // against the pairing session's submission limit.
            if !verify_pop(&payload.sign_pub, &bind_hash, &payload.pop) {
                anyhow::bail!("proof-of-possession verification failed");
            }
            if !version_ok {
                let mut session = hs.into_session()?;
                refuse_version(socket, &mut session, client_v).await?;
                anyhow::bail!("refused pair request from protocol version {client_v}");
            }
            let noise_pub = hs
                .remote_static()
                .ok_or_else(|| anyhow::anyhow!("no client static"))?;
            let mut session = hs.into_session()?;
            // Allow loopback only for local test stacks. On real servers it
            // identifies a host process rather than the pairing session's peer.
            let loopback_is_peer = app.test_tunnel_address_base.is_some();
            let submitted = app.pairing.submit(
                arrived_in,
                peer_ip,
                loopback_is_peer,
                crate::pairing_session::Request {
                    noise_pub: noise_pub.clone(),
                    sign_pub: payload.sign_pub,
                    code: payload.code,
                },
                std::time::Instant::now(),
            );
            match submitted {
                Ok(crate::pairing_session::Submitted::Waiting(ticket)) => {
                    Ok(Handshaken::Awaiting(session, ticket))
                }
                // Retry the paired response after checking the current registry,
                // so a device removed since approval cannot reconnect through the
                // retained pairing-session snapshot.
                Ok(crate::pairing_session::Submitted::AlreadyPaired(paired)) => {
                    let confirmed = {
                        let _guard = app.registry_lock.lock().await;
                        let reg = Registry::load_or_create(&app.registry_path)?;
                        confirm_paired(&reg, &noise_pub, &paired)
                    };
                    let Some(device) = confirmed else {
                        refuse_pairing(socket, &mut session, PairRefusal::Expired).await;
                        anyhow::bail!("a paired device asked again and is no longer enrolled");
                    };
                    send_encrypted(
                        socket,
                        &mut session,
                        &ServerMsg::Paired {
                            device_id: device.device_id.clone(),
                        },
                    )
                    .await?;
                    tracing::info!(device = %device.device_id, "told a phone it had already paired");
                    Ok(Handshaken::Ready(device, session))
                }
                Err(reason) => {
                    refuse_pairing(socket, &mut session, reason).await;
                    anyhow::bail!("pair request refused: {}", reason.as_wire())
                }
            }
        }
        Hello::Resume { .. } => {
            let mut hs = Handshake::ik_responder(&app.keys.noise_priv)?;
            let m1 = next_binary(socket).await?;
            hs.read(&m1)?;
            let remote = hs
                .remote_static()
                .ok_or_else(|| anyhow::anyhow!("no client static"))?;
            // After authenticating message 1, close repeated version-mismatched
            // resumes before message 2 or registry access. The first attempt still
            // receives the full encrypted diagnostic.
            //
            // Only enrolled keys enter the recent-refusal set. Unknown keys also
            // close before message 2, so the repeat path reveals no additional
            // enrolment information and avoids repeated registry work.
            if !version_ok && app.refusals.is_recent(&remote, std::time::Instant::now()) {
                let _ = socket.send(Message::Close(None)).await;
                anyhow::bail!(
                    "closing a repeat resume from protocol version {client_v} before msg2"
                );
            }
            // Use the same registry mutex as writers, though this lookup needs
            // no atomic write sequence.
            let device = {
                let _guard = app.registry_lock.lock().await;
                let reg = Registry::load_or_create(&app.registry_path)?;
                reg.by_noise_pub(&remote)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown device key; refusing resume"))?
            };
            socket.send(Message::Binary(hs.write()?)).await?;
            let mut session = hs.into_session()?;
            // Send version diagnostics only after resolving an enrolled identity,
            // as pairing does after possession proof.
            if !version_ok {
                // Record only enrolled keys to bound the recent-refusal set. Refused
                // pairings do not enrol a device and are operator-initiated attempts,
                // so they do not enter the resume retry cache.
                app.refusals.note(&remote, std::time::Instant::now());
                refuse_version(socket, &mut session, client_v).await?;
                anyhow::bail!("refused resume from protocol version {client_v}");
            }
            Ok(Handshaken::Ready(device, session))
        }
    }
}

/// Recheck current enrolment rather than using the approval-time copy.
/// Refuse keys that are absent or now belong to another identity.
pub fn confirm_paired(reg: &Registry, noise_pub: &[u8], paired: &Device) -> Option<Device> {
    reg.by_noise_pub(noise_pub)
        .filter(|d| d.device_id == paired.device_id && d.sign_pub == paired.sign_pub)
        .cloned()
}

async fn refuse_pairing(socket: &mut WebSocket, session: &mut Session, reason: PairRefusal) {
    let _ = send_encrypted(socket, session, &ServerMsg::PairRefused { reason }).await;
    let _ = socket.send(Message::Close(None)).await;
}

/// The approval wait is bounded by the pairing session lifetime, not handshake
/// time. Connection closure drops the ticket and withdraws the request so a
/// reloaded phone can retry.
async fn await_approval(
    socket: &mut WebSocket,
    session: &mut Session,
    mut ticket: crate::pairing_session::Ticket,
    shutdown: &Shutdown,
) -> anyhow::Result<Option<Device>> {
    use crate::pairing_session::Decision;
    let left = ticket
        .deadline()
        .saturating_duration_since(std::time::Instant::now());
    let waited = tokio::select! {
        decided = tokio::time::timeout(left, ticket.decision()) => Some(decided),
        () = until_closed(socket) => {
            tracing::info!("a pairing request was withdrawn: its connection closed");
            return Ok(None);
        }
        () = shutdown.clone().fired() => None,
    };
    let decision = match waited {
        Some(Ok(decision)) => decision,
        // Preserve an approval that raced the timeout instead of falsely
        // reporting expiry.
        Some(Err(_)) => ticket
            .withdraw()
            .unwrap_or(Decision::Refused(PairRefusal::Expired)),
        // Send any completed pairing decision before shutdown closes the socket.
        None => {
            if let Some(Decision::Paired(device)) = ticket.withdraw() {
                let _ = send_encrypted(
                    socket,
                    session,
                    &ServerMsg::Paired {
                        device_id: device.device_id.clone(),
                    },
                )
                .await;
            }
            let _ = socket.send(Message::Close(None)).await;
            return Ok(None);
        }
    };
    drop(ticket);
    match decision {
        Decision::Paired(device) => {
            send_encrypted(
                socket,
                session,
                &ServerMsg::Paired {
                    device_id: device.device_id.clone(),
                },
            )
            .await?;
            tracing::info!(device = %device.device_id, name = %device.name, "paired by code");
            Ok(Some(device))
        }
        Decision::Refused(reason) => {
            refuse_pairing(socket, session, reason).await;
            tracing::info!(
                reason = reason.as_wire(),
                "a pairing request ended unpaired"
            );
            Ok(None)
        }
    }
}

async fn until_closed(socket: &mut WebSocket) {
    // The phone must send no encrypted frames while waiting: discarding
    // one here without decrypting would desynchronize Noise counters.
    loop {
        match socket.recv().await {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
            Some(Ok(_)) => continue,
        }
    }
}

async fn connection(
    mut socket: WebSocket,
    app: Arc<App>,
    shutdown: Shutdown,
    peer_ip: std::net::IpAddr,
) -> anyhow::Result<()> {
    // Include hello and all handshake messages in one timeout so a client
    // that stalls at any stage cannot retain a connection indefinitely.
    let handshaken =
        match tokio::time::timeout(app.handshake_timeout, handshake(&mut socket, &app, peer_ip))
            .await
        {
            Ok(res) => res?,
            Err(_) => anyhow::bail!("handshake timed out"),
        };
    // Typing a code can outlast a handshake timeout. Use the pairing
    // session's lifetime for approval after completing the handshake.
    let (device, mut session) = match handshaken {
        Handshaken::Ready(device, session) => (device, session),
        Handshaken::Awaiting(mut session, ticket) => {
            match await_approval(&mut socket, &mut session, ticket, &shutdown).await? {
                Some(device) => (device, session),
                None => return Ok(()),
            }
        }
    };
    // Retaining a `Registry` across an await would retain its cross-process
    // lock during suspension.
    {
        let _guard = app.registry_lock.lock().await;
        // Use either synthetic or observed address recording. Do not overwrite
        // a test assignment on a later local connection.
        let noted = match app.test_tunnel_address_base.as_deref() {
            Some(base) => note_test_connection(
                &app.registry_path,
                &device.device_id,
                base,
                &app.wg.subnet_base,
                proto::frame::now_ms(),
            ),
            None => note_connection(
                &app.registry_path,
                &device.device_id,
                peer_ip,
                &app.wg.subnet_base,
                proto::frame::now_ms(),
            ),
        };
        if let Err(err) = noted {
            // Keep the authenticated connection if address recording fails. Losing
            // bookkeeping must not discard an otherwise working session.
            tracing::warn!(device = %device.device_id, error = %err, "could not note the tunnel address");
        }
    }
    // Allocate before building the session so app opens identify their
    // requesting connection. The device-level `direct` map reaches only
    // the newest connection, which may be a different tab.
    let conn = app.answers.next_id();
    // Notify the control plane on closure only if this connection opened
    // an app. Other connections have no associated app there, and sending
    // notices for them adds unnecessary link traffic.
    let mut opened_app = false;
    let mut state = SessionState::new(device.clone(), app.nonces.clone())
        .for_connection(conn, app.tunel_origin.clone());
    let mut live = app.hub.lock().await.subscribe_live();
    // Subscribe separately for each connection. The device-level map
    // replaces older entries, but revocation must close every connection
    // for that device, including an installed app and a second tab.
    let mut revoked_rx = app.revoked.subscribe();
    // Hold the shutdown guard only after authentication, until this
    // connection returns. Handshakes have no authenticated session to close
    // gracefully and must not delay shutdown by their full timeout.
    let _open = shutdown.open_guard();
    let (direct_tx, mut direct_rx) = mpsc::channel::<ServerMsg>(64);
    // Connection-owned jobs are reaped below and cancelled when it closes.
    let mut decision_jobs = tokio::task::JoinSet::<anyhow::Result<()>>::new();
    app.direct
        .lock()
        .await
        .insert(device.device_id.clone(), direct_tx.clone());

    let result: anyhow::Result<()> = async {
        loop {
            tokio::select! {
                incoming = socket.recv() => {
                    let Some(msg) = incoming else { return Ok(()) };
                    let Message::Binary(ct) = msg? else { continue };
                    let msg: ClientMsg = serde_json::from_slice(&session.decrypt(&ct)?)?;
                    let effects = state.handle(&mut *app.hub.lock().await, msg);
                    for effect in effects {
                        match effect {
                            Effect::ToClient(sm) => send_encrypted(&mut socket, &mut session, &sm).await?,
                            Effect::DictateBegin { device_id, begin, frame } => {
                                let route = (device_id.clone(), begin.request_id.clone());
                                let reserved = {
                                    use std::collections::hash_map::Entry;
                                    let mut routes = app.dictation_direct.lock().await;
                                    match routes.entry(route.clone()) {
                                        Entry::Vacant(entry) => {
                                            entry.insert(direct_tx.clone());
                                            true
                                        }
                                        Entry::Occupied(_) => false,
                                    }
                                };
                                let outcome = if reserved {
                                    app.dictation.begin(&device_id, frame)
                                } else {
                                    crate::dictation::BeginOutcome::Failed(
                                        proto::dictation::DictationFailureReason::Busy,
                                    )
                                };
                                let frame = match outcome {
                                    crate::dictation::BeginOutcome::Ready(ready) =>
                                        control_frame(proto::dictation::DICTATION_READY, ready.to_body()),
                                    crate::dictation::BeginOutcome::Failed(reason) => {
                                        if reserved {
                                            let mut routes = app.dictation_direct.lock().await;
                                            if routes
                                                .get(&route)
                                                .is_some_and(|tx| tx.same_channel(&direct_tx))
                                            {
                                                routes.remove(&route);
                                            }
                                        }
                                        let failure = proto::dictation::DictationFailed {
                                            model_id: begin.model_id,
                                            request_id: begin.request_id,
                                            stage: proto::dictation::DictationFailureStage::Admission,
                                            reason,
                                        };
                                        control_frame(proto::dictation::DICTATION_FAILED, failure.to_body())
                                    }
                                };
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                            Effect::ToCp(mut tc) => {
                                opened_app |= matches!(tc, proto::link::TunToCp::OpenApp { .. });
                                // Record the reply route before sending so a fast answer cannot
                                // arrive before its connection is registered.
                                app.answers.stamp(&mut tc, conn, &direct_tx, None).await;
                                if let proto::link::TunToCp::TailRequest { device_id, channel, ask, tail, .. } = &tc {
                                    tracing::info!(%device_id, channel, conn, ask, tail, "tail subscribe received");
                                }
                                app.cp_tx.send(tc).await?
                            }
                            Effect::ToCpDroppable(tc) => {
                                forward_droppable(&app.cp_tx, tc);
                            }
                            Effect::RangeToCp { mut msg, rid } => {
                                app.answers.stamp(&mut msg, conn, &direct_tx, rid).await;
                                app.cp_tx.send(msg).await?
                            }
                            Effect::ToUpdater(tc @ proto::update::TunToUpdater::Response { .. }) => {
                                let app = app.clone();
                                let mut job = Box::pin(async move {
                                    app.deploy_decisions.forward(&app.updater_tx, tc).await?;
                                    Ok(())
                                });
                                // Poll once without waiting: register this decision with the
                                // FIFO request gate before reading a later decision. A task
                                // takes over pending work without suspending the reader.
                                if let Some(done) = poll_decision_once(job.as_mut()) {
                                    done?;
                                } else {
                                    decision_jobs.spawn(job);
                                }
                            }
                            // The updater queue exists even without `card_socket`. Configured
                            // connections drain through `cardlink`. Without configuration,
                            // its fallback drains the queue. While a configured updater cannot
                            // connect, this bounded queue can fill and suspend this device
                            // handler. See `cardlink`.
                            Effect::ToUpdater(tc) => app.updater_tx.send(tc).await?,
                            Effect::DeployDecline { request_id, nonce } => {
                                let app = app.clone();
                                let direct = direct_tx.clone();
                                let mut job = Box::pin(async move {
                                    let cancelled = app.deploy_decisions.decline(&request_id).await;
                                    let mut frame = control_frame("deploy_decline_answer", serde_json::json!({
                                        "request_id": request_id, "nonce": nonce,
                                        "result": if cancelled { "cancelled" } else { "refused" },
                                    }));
                                    frame.channel = proto::update::UPDATE.into();
                                    let _ = direct.send(ServerMsg::Frame { frame }).await;
                                    Ok(())
                                });
                                // Start the deadline and join the request gate in reader order.
                                if let Some(done) = poll_decision_once(job.as_mut()) {
                                    done?;
                                } else {
                                    decision_jobs.spawn(job);
                                }
                            }
                            // Reply only to this connection. Publishing a registry listing would
                            // broadcast it and assign a log position to a direct state query.
                            // Keep the registry in a scope with no awaits after construction so
                            // its cross-process lock cannot span network waits.
                            Effect::ListDevices { device_id } => {
                                let frame = {
                                    let _guard = app.registry_lock.lock().await;
                                    let reg = Registry::load_or_create(&app.registry_path)?;
                                    device_list_frame(reg.devices(), &device_id)
                                };
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                            // On success, return the stored listing to this connection so the
                            // phone renders the persisted name. Other devices refresh on their
                            // next query.
                            Effect::Rename { device_id, name } => {
                                let answer = {
                                    let _guard = app.registry_lock.lock().await;
                                    let mut reg = Registry::load_or_create(&app.registry_path)?;
                                    match reg.rename(&device_id, &name) {
                                        Ok(()) => Ok(device_list_frame(reg.devices(), &device_id)),
                                        Err(RegistryError::BlankName) => Ok(rename_refused_frame(RenameRefusal::Blank)),
                                        Err(RegistryError::NameTooLong) => Ok(rename_refused_frame(RenameRefusal::TooLong)),
                                        Err(err) => Err(err),
                                    }
                                };
                                let msg = match answer {
                                    Ok(frame) => ServerMsg::Frame { frame },
                                    Err(err) => {
                                        tracing::warn!(device = %device_id, error = %err, "a rename was not stored");
                                        ServerMsg::Error { message: format!("the name was not stored: {err}") }
                                    }
                                };
                                send_encrypted(&mut socket, &mut session, &msg).await?;
                            }
                            // This daemon owns the registry and helper connection. Preserve signed
                            // bytes for the helper's independent verification.
                            //
                            // Await revocation inline because this loop owns the reply socket.
                            // The helper request has its own deadline. During the operation, this
                            // connection reads no other messages.
                            Effect::Revoke { requester, target, nonce, payload, sig } => {
                                let outcome = crate::revoke::run(&app, &requester, &target, &payload, &sig).await;
                                tracing::info!(%requester, %target, ?outcome, "a revoke was asked for");
                                let frame = revoke_ack_frame(&nonce, &target, &outcome);
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                            Effect::SetPush { device_id, subscription } => {
                                // Prevent an enrolled sender storing an SSRF target for later push POSTs.
                                if let Err(reason) = crate::push::validate_subscription(&subscription) {
                                    tracing::warn!(%device_id, %reason, "rejecting push subscription with disallowed endpoint");
                                } else {
                                    let _guard = app.registry_lock.lock().await;
                                    let mut reg = Registry::load_or_create(&app.registry_path)?;
                                    if let Err(e) = reg.set_push_subscription(&device_id, &subscription) {
                                        tracing::warn!(%device_id, error = %e, "failed to store push subscription");
                                    }
                                }
                            }
                            Effect::SetNotify { device_id, model_id, on } => {
                                // Compute the owned reply under the registry lock and release it
                                // before sending, so a stalled phone cannot block other writers.
                                let stored = {
                                    let _guard = app.registry_lock.lock().await;
                                    let mut reg = Registry::load_or_create(&app.registry_path)?;
                                    if let Err(e) = reg.set_notify(&device_id, &model_id, on) {
                                        tracing::warn!(%device_id, %model_id, error = %e, "failed to store notification choice");
                                    }
                                    reg.notify_models(&device_id)
                                };
                                // Echo the registry set after the update attempt rather than the
                                // requested choice, so the phone reflects server notification state.
                                let frame = crate::session::notify_state_frame(&stored);
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                        }
                    }
                }
                done = decision_jobs.join_next(), if !decision_jobs.is_empty() => {
                    done.expect("a pending decision job")??;
                }
                live_frame = live.recv() => {
                    match live_frame {
                        Ok(frame) if state.on_live(&frame) => {
                            send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            send_encrypted(&mut socket, &mut session, &ServerMsg::Error {
                                message: "live stream lagged; resubscribe".into(),
                            }).await?;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
                direct = direct_rx.recv() => {
                    if let Some(sm) = direct {
                        send_encrypted(&mut socket, &mut session, &sm).await?;
                    }
                }
                // Send Close during shutdown: upgraded WebSockets have no request end
                // or keep-alive expiry to finish a drain. Exiting without Close resets
                // the connection and delays app reconnection until its own timeout.
                () = shutdown.clone().fired() => {
                    let _ = socket.send(Message::Close(None)).await;
                    tracing::info!(device = %device.device_id, "closing a connection because the daemon is stopping");
                    return Ok(());
                }
                // After revocation, close without a device-specific diagnostic. The
                // identity is absent, so reconnection fails as an ordinary link loss.
                revoked = revoked_rx.recv() => {
                    match revoked {
                        Ok(id) if id == device.device_id => {
                            // Send Close so the app does not retain an unanswered connection.
                            let _ = socket.send(Message::Close(None)).await;
                            tracing::info!(device = %device.device_id, "closing a revoked device's connection");
                            return Ok(());
                        }
                        Ok(_) => {}
                        // Recheck enrolment after lag because a dropped broadcast may have
                        // named this device. Do not assume either enrolment or revocation.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let still_enrolled = {
                                let _guard = app.registry_lock.lock().await;
                                Registry::load_or_create(&app.registry_path)
                                    .map(|reg| reg.device(&device.device_id).is_some())
                                    // A failed registry read does not prove revocation. Keep this
                                    // connection and recheck on the next handshake.
                                    .unwrap_or(true)
                            };
                            if !still_enrolled {
                                let _ = socket.send(Message::Close(None)).await;
                                tracing::info!(device = %device.device_id, "closing a connection whose device is no longer enrolled");
                                return Ok(());
                            }
                        }
                        // The `App` normally retains the sender. If it closes, end the
                        // connection instead of repeatedly polling a closed channel.
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
    }
    .await;

    {
        let mut direct = app.direct.lock().await;
        if direct
            .get(&device.device_id)
            .is_some_and(|tx| tx.same_channel(&direct_tx))
        {
            direct.remove(&device.device_id);
        }
    }
    app.dictation_direct
        .lock()
        .await
        .retain(|_, tx| !tx.same_channel(&direct_tx));
    app.answers.forget_conn(conn).await;
    // Notify closure on every exit path after an app open. Receipt starts
    // the app's disconnect grace. Await queue room up to
    // `CONNECTION_GONE_SEND_TIMEOUT` so a temporarily full queue does not
    // leave the app running indefinitely.
    if opened_app {
        tell_connection_gone(&app.cp_tx, conn, CONNECTION_GONE_SEND_TIMEOUT).await;
    }
    result
}

/// Returns whether the message was queued. A diagnostics piece must never
/// wait for room that controls are using; its number shows the gap.
fn forward_droppable(tx: &mpsc::Sender<proto::link::TunToCp>, msg: proto::link::TunToCp) -> bool {
    match tx.try_send(msg) {
        Ok(()) => true,
        Err(err) => {
            tracing::debug!(error = %err, "a diagnostics piece was dropped");
            false
        }
    }
}

/// The cleanup timeout bounds the wait when the control-plane queue is full or
/// disconnected. If the notice times out, log its loss. The opened app then
/// needs another stop path because its disconnect grace never began.
const CONNECTION_GONE_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Its receipt starts the app's disconnect grace period.
async fn tell_connection_gone(
    cp_tx: &mpsc::Sender<proto::link::TunToCp>,
    conn: u64,
    limit: std::time::Duration,
) {
    let msg = proto::link::TunToCp::ConnectionGone { conn };
    match tokio::time::timeout(limit, cp_tx.send(msg)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(conn, error = %err, "could not tell the control plane a connection closed");
        }
        Err(_) => {
            tracing::warn!(
                conn,
                "control plane queue stayed full; the notice that a connection closed was lost"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn decision_initial_poll_registers_its_gate_with_exhausted_budget() {
        tokio::spawn(async {
            let gate = tokio::sync::Mutex::new(());
            let held = gate.lock().await;
            let mut first = Box::pin(gate.lock());
            while tokio::task::coop::has_budget_remaining() {
                tokio::task::consume_budget().await;
            }
            assert!(poll_decision_once(first.as_mut()).is_none());
            assert!(
                !tokio::task::coop::has_budget_remaining(),
                "the initial poll must restore the reader's exhausted budget"
            );
            drop(held);

            // Poll the later worker first, with budget available, without
            // relying on which spawned worker the runtime schedules first.
            let mut second = Box::pin(gate.lock());
            assert!(
                tokio::task::unconstrained(second.as_mut())
                    .now_or_never()
                    .is_none(),
                "a later decision overtook the initial poll's gate registration"
            );
            let first_guard = tokio::task::unconstrained(first.as_mut())
                .now_or_never()
                .expect("the first decision owns the released gate");
            assert!(
                tokio::task::unconstrained(second.as_mut())
                    .now_or_never()
                    .is_none(),
                "the second decision must wait for the first to finish"
            );
            drop(first_guard);
            assert!(
                tokio::task::unconstrained(second.as_mut())
                    .now_or_never()
                    .is_some(),
                "the second decision acquires the gate after the first finishes"
            );
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_full_queue_drops_a_piece_without_waiting() {
        let (tx, mut rx) = mpsc::channel(1);
        assert!(forward_droppable(
            &tx,
            proto::link::TunToCp::ConnectionGone { conn: 1 }
        ));
        assert!(!forward_droppable(
            &tx,
            proto::link::TunToCp::ConnectionGone { conn: 2 }
        ));
        assert_eq!(
            rx.try_recv().ok(),
            Some(proto::link::TunToCp::ConnectionGone { conn: 1 })
        );
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn connection_gone_waits_for_a_full_queue_to_drain() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(proto::link::TunToCp::ConnectionGone { conn: 1 })
            .await
            .unwrap();
        let told = tokio::spawn({
            let tx = tx.clone();
            async move { tell_connection_gone(&tx, 7, CONNECTION_GONE_SEND_TIMEOUT).await }
        });
        tokio::task::yield_now().await;
        assert!(!told.is_finished());
        assert_eq!(
            rx.recv().await,
            Some(proto::link::TunToCp::ConnectionGone { conn: 1 })
        );
        told.await.unwrap();
        assert_eq!(
            rx.recv().await,
            Some(proto::link::TunToCp::ConnectionGone { conn: 7 })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn connection_gone_gives_up_at_the_ceiling_on_a_wedged_queue() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(proto::link::TunToCp::ConnectionGone { conn: 1 })
            .await
            .unwrap();
        tell_connection_gone(&tx, 7, CONNECTION_GONE_SEND_TIMEOUT).await;
        assert_eq!(
            rx.recv().await,
            Some(proto::link::TunToCp::ConnectionGone { conn: 1 })
        );
        assert!(rx.try_recv().is_err(), "the lost notice must not appear");
    }

    fn enrol(path: &std::path::Path, name: &str) -> String {
        let keys = proto::identity::Keys::generate();
        let mut reg = Registry::load_or_create(path).unwrap();
        reg.enroll(name, &keys.noise_pub, &keys.device_id())
            .unwrap()
            .device_id
    }

    fn address_of(path: &std::path::Path, id: &str) -> Option<String> {
        Registry::load_or_create(path)
            .unwrap()
            .device(id)
            .and_then(|d| d.last_ip.clone())
    }

    /// List-position allocation would move a surviving record onto a
    /// removed device's address. Reusing that address for a new enrolment
    /// would then create a false `peer-shared` revocation refusal.
    #[test]
    fn an_assigned_address_is_kept_and_a_freed_one_goes_to_the_next_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let first = enrol(&path, "one");
        let second = enrol(&path, "two");
        for id in [&first, &second] {
            note_test_connection(&path, id, "10.99.0.", "10.7.0", 1_700_000_000_000).unwrap();
        }
        assert_eq!(address_of(&path, &first).as_deref(), Some("10.99.0.2"));
        assert_eq!(address_of(&path, &second).as_deref(), Some("10.99.0.3"));

        note_test_connection(&path, &first, "10.99.0.", "10.7.0", 1_700_000_009_000).unwrap();
        assert_eq!(address_of(&path, &first).as_deref(), Some("10.99.0.2"));

        Registry::load_or_create(&path)
            .unwrap()
            .remove(&first)
            .unwrap();
        let third = enrol(&path, "three");
        note_test_connection(&path, &third, "10.99.0.", "10.7.0", 1_700_000_010_000).unwrap();
        assert_eq!(
            address_of(&path, &second).as_deref(),
            Some("10.99.0.3"),
            "a survivor moved when another device was removed"
        );
        assert_eq!(
            address_of(&path, &third).as_deref(),
            Some("10.99.0.2"),
            "the freed address did not go to the next enrolment"
        );
    }

    /// A pairing retry must reflect registry changes after approval,
    /// including renames and removal, instead of the retained snapshot.
    #[test]
    fn a_paired_device_is_confirmed_from_the_registry_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let keys = proto::identity::Keys::generate();
        let paired = Registry::load_or_create(&path)
            .unwrap()
            .enroll("iPad", &keys.noise_pub, &keys.device_id())
            .unwrap();
        Registry::load_or_create(&path)
            .unwrap()
            .rename(&paired.device_id, "Kitchen iPad")
            .unwrap();
        let reg = Registry::load_or_create(&path).unwrap();
        let fresh = confirm_paired(&reg, &keys.noise_pub, &paired).expect("still enrolled");
        assert_eq!(
            fresh.name, "Kitchen iPad",
            "the approval-time copy was used"
        );
        drop(reg);

        Registry::load_or_create(&path)
            .unwrap()
            .remove(&paired.device_id)
            .unwrap();
        let reg = Registry::load_or_create(&path).unwrap();
        assert!(
            confirm_paired(&reg, &keys.noise_pub, &paired).is_none(),
            "a removed device was confirmed"
        );
    }

    #[test]
    fn a_base_spelled_without_its_trailing_dot_assigns_the_same_address() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let id = enrol(&path, "one");
        note_test_connection(&path, &id, "10.99.0", "10.7.0", 1_700_000_000_000).unwrap();
        assert_eq!(address_of(&path, &id).as_deref(), Some("10.99.0.2"));
    }
}

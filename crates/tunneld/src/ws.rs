use crate::app::{App, ServeState, Shutdown};
use crate::registry::{Device, Registry, RegistryError};
use crate::session::{Effect, SessionState};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use proto::frame::PROTO_V;
use proto::identity::verify_pop;
use proto::noise::{Handshake, Session};
use proto::payload::{
    DeviceList, DeviceRow, RenameRefusal, RenameRefused, RevokeAck, ServerPayload,
};
use proto::wire::{ClientMsg, Hello, PairPayload, PairRefusal, PairRequestPayload, ServerMsg};
use std::sync::Arc;
use tokio::sync::mpsc;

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

/// Records the tunnel address a device just connected from.
///
/// A free function rather than an inline block so it is callable without a
/// socket. The path it is on cannot be exercised end to end here — every test
/// stack connects over loopback, which `note_seen` refuses on purpose — and
/// asserting that nothing was written would pass just as happily with this
/// call deleted. So the assertion this side can make is a direct one, against
/// a real address.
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

/// Gives a device an invented tunnel address, once, when a config names a base
/// to invent one from.
///
/// **A test seam, and it exists because the real path cannot be reached on one
/// machine.** [`note_connection`] above records the address a device connected
/// from, and `note_seen` refuses loopback on purpose — so a stack whose phone,
/// daemons and residents are all one host produces no revocable record at all,
/// and every story about taking a device's access away would be a story about
/// the desk-instruction branch. See `Config::test_tunnel_address_base` for why
/// the knob is readable by an ordinarily built daemon.
///
/// **Assigned once and never moved.** A device that already has an address
/// keeps it, whatever this is asked; only a record with none is given one, and
/// the one it is given is the lowest free host from 2 among the addresses
/// already on record — the rule [`crate::wg_enroll::next_free_host`] applies to
/// a real interface. So removing a device does not renumber the survivors: it
/// frees an address for the *next* enrolment, which is the reuse a real subnet
/// has and the reuse the helper's own guard exists for. Numbering by position
/// in the list would move every later device onto a removed one's address, and
/// two records naming one address is a collision this server refuses to revoke
/// at all.
///
/// A record that never connects is never given one — which is what lets a
/// fixture seed a device that has to read as un-revocable.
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
    // Written with the trailing dot or without it; a base that has to be
    // spelled exactly one way is a config line whose failure is a device that
    // silently never becomes revocable.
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

/// The lowest host from 2 that no record already names under `prefix`.
///
/// From 2 rather than 1 because a server holds `.1`, and `note_seen` refuses
/// that address outright — an assignment that produced it would be dropped in
/// silence and the device would read as un-revocable for reasons nothing names.
fn next_free_test_host(devices: &[Device], prefix: &str) -> Option<u8> {
    let used: std::collections::HashSet<u8> = devices
        .iter()
        .filter_map(|d| d.last_ip.as_deref())
        .filter_map(|ip| ip.strip_prefix(prefix))
        .filter_map(|host| host.parse::<u8>().ok())
        .collect();
    (2u8..=254).find(|host| !used.contains(host))
}

/// The channel a listing and an ack are answered on. Neither is ever stored:
/// both are addressed to the one connection that asked, out of state this
/// daemon holds rather than out of a trace, so there is no sequence for either
/// to occupy.
const CONTROL: &str = "control";

/// The kind carrying the answer to `list_devices`.
///
/// Taken from the module that types the body rather than spelled again here:
/// a kind word written twice is a kind word that can drift, and the shape and
/// its name belong together.
const DEVICE_LIST: &str = proto::payload::DEVICE_LIST;

/// The kind carrying the outcome of a `revoke_device`, correlated by the
/// nonce the device signed.
const REVOKE_ACK: &str = proto::payload::REVOKE_ACK;

/// How many hex characters of a signing key an operator is asked to compare.
///
/// The same length `tunel-updated trust` already asks for, and the same
/// ceremony: the phone prints it, the operator reads it out at the desk, and
/// `tunneld revoke` matches it whole. Short enough to compare by eye, and the
/// comparison is between two values the operator can see rather than a search
/// over a namespace an attacker can grind.
const FINGERPRINT_HEX: usize = 16;

/// Composes the answer to `list_devices` for the device that asked.
///
/// The rows are [`proto::payload::DeviceRow`], the same declaration the phone's
/// validator is measured against, so this daemon can no longer describe a row
/// one way while the reader expects another. What each field means is written
/// there; every one of them is decided *here*, because each is a statement
/// about what this server can do and the app has no way to work any of them
/// out.
///
/// `asking` comes from the Noise session, never from the frame: it is what
/// marks the one row that gets no revoke control, and reading it out of a body
/// would let an enrolled phone ask for a listing that lies about which device
/// the operator is holding. The app must never derive `this_one` by comparing
/// ids it holds, for the same reason.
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

/// The answer to a rename the registry turned away, with its word.
fn rename_refused_frame(reason: RenameRefusal) -> proto::frame::Frame {
    control_frame(
        proto::payload::RENAME_REFUSED,
        RenameRefused { reason }.to_body(),
    )
}

/// Composes the answer to a `revoke_device`, whatever the outcome was.
///
/// **Always answered, and always with the nonce the device signed.** The phone
/// is holding that nonce against a spinner; an outcome that reached it as no
/// frame at all, or as one naming no nonce, would leave that sheet waiting for
/// ever. `ok` is `true` for one outcome only — the one where every step ran.
fn revoke_ack_frame(
    nonce: &str,
    target: &str,
    outcome: &crate::revoke::RevokeOutcome,
) -> proto::frame::Frame {
    use crate::revoke::RevokeOutcome;
    let (ok, reason) = match outcome {
        RevokeOutcome::Ok { .. } => (true, None),
        RevokeOutcome::Refused(word) => (false, Some((*word).to_string())),
        // The helper's own words, carried verbatim rather than translated into
        // this server's vocabulary: its refusals are about the tunnel and this
        // server's are about itself, and collapsing the two would tell an
        // operator to do the wrong thing.
        RevokeOutcome::HelperSaid(said) => (false, Some(said.clone())),
        // The failure that must never be reported as success: the device is
        // off the tunnel and its record is still here.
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

/// A frame on `control` addressed to one connection and stored nowhere.
///
/// `seq: 0` for the reason a read's answer carries it: nothing put this in a
/// log, so it has no position in one, and a larger placeholder would make the
/// app's gap detection walk a backlog that does not exist.
fn control_frame(kind: &str, body: serde_json::Value) -> proto::frame::Frame {
    proto::frame::Frame {
        v: PROTO_V,
        channel: CONTROL.to_string(),
        model_id: None,
        seq: 0,
        ts: proto::frame::now_ms(),
        kind: kind.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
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

/// The sentence a client on the wrong schema is given, and the only sentence
/// it is given. It names both versions because "out of date" without them is
/// unfalsifiable from the operator's side: they cannot tell a stale app from a
/// server that never deployed.
fn version_refusal(client_v: u16) -> String {
    format!(
        "This app is out of date and the server will not talk to it. \
         Force-close it and open it again to get the current version. \
         server v{PROTO_V} · this app v{client_v}"
    )
}

/// Says why, then hangs up.
///
/// The refusal rides `ServerMsg::Error` because that is the one shape a client
/// too old to understand this server can still read; see the note on the
/// variant. It goes out encrypted, which is why every caller reaches this only
/// after the Noise handshake has completed — a check that answered before then
/// would be an oracle anyone who could open a socket could query.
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
    // Closed deliberately rather than by dropping the socket: the refusal is
    // the last thing this connection has to say, and a client left holding an
    // open socket waits on a server that will never answer it.
    let _ = socket.send(Message::Close(None)).await;
    Ok(())
}

/// Where a connection stands once its handshake is done.
enum Handshaken {
    /// An enrolled device, by token pairing or by resume.
    Ready(Device, Session),
    /// A code pairing whose keys are proven and whose request is waiting on
    /// the operator. The wait is the caller's, outside the handshake's budget.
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
    // One accepted schema, exactly. Older is a stale app; newer cannot be
    // served by a server that does not know its shapes. Both are told the same
    // thing, since the app is served by this daemon and can only be behind it.
    let client_v = hello.version();
    let version_ok = client_v == PROTO_V;
    match hello {
        Hello::Pair { .. } => {
            let mut hs = Handshake::xx_responder(&app.keys.noise_priv)?;
            // msg1
            let m1 = next_binary(socket).await?;
            hs.read_payload(&m1)?;
            // msg2
            socket.send(Message::Binary(hs.write_payload(&[])?)).await?;
            // Capture the post-msg2 hash the client bound its PoP to.
            let bind_hash = hs.handshake_hash();
            // msg3: encrypted enrollment payload
            let m3 = next_binary(socket).await?;
            let payload_bytes = hs.read_payload(&m3)?;
            let payload: PairPayload = serde_json::from_slice(&payload_bytes)
                .map_err(|e| anyhow::anyhow!("malformed pair payload: {e}"))?;
            // Verify PoP BEFORE burning the token, so a forged PoP wastes nothing.
            if !verify_pop(&payload.sign_pub, &bind_hash, &payload.pop) {
                anyhow::bail!("proof-of-possession verification failed");
            }
            // The version gate sits here, between two things that both matter.
            // After proof-of-possession, so a peer that cannot prove it holds
            // the key learns nothing from it. Before the one-time token is
            // redeemed, so a pairing this server refuses costs the operator
            // nothing: the token is still good, and no half-enrolled device is
            // left in a registry that has no way to remove one.
            if !version_ok {
                let mut session = hs.into_session()?;
                refuse_version(socket, &mut session, client_v).await?;
                anyhow::bail!("refused pairing from protocol version {client_v}");
            }
            // Hold the registry lock across the whole redeem-token -> enroll
            // sequence so two concurrent pairings can't both read the
            // registry before either writes back. Each step still reloads
            // from disk (`Registry::load_or_create`) rather than caching in
            // `App`, because `tunneld issue-token` writes registry.json from a
            // separate process and the daemon must see those writes.
            //
            // Everything the critical section needs to *send* over the
            // network is computed here as a plain owned value (`device`); the
            // lock is dropped before any `send_encrypted` so a slow/stalled
            // client can't stall other concurrent pairings or
            // `Effect::SetPush` waiting on the same lock.
            let device = {
                let _guard = app.registry_lock.lock().await;
                // Fail-closed: redeem the single-use token only after PoP holds.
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
            // Read now, at hello, so a request belongs to the session that was
            // open when its connection began. One that began under no session,
            // or under one since closed and reopened, never enters the next.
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
            // Exactly as the token path: possession first, so a peer that
            // cannot prove it holds the key reaches no session and spends
            // none of its submissions.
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
            // Loopback counts as the session's peer only under the test seam,
            // where every phone connects from loopback. On every real server a
            // loopback source is a process on this host and is refused.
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
                // This phone's keys were enrolled by this session and the
                // answer never reached it: tell it now.
                // Confirmed against the registry first, so a device removed
                // since it paired cannot come back through this door.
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
            // A device refused a moment ago, coming straight back: close
            // before msg2 and say nothing.
            //
            // Reading msg1 has already authenticated the peer's static key —
            // the AEAD tag it carries cannot be produced without the private
            // half — so this decides nothing about a device on unproven
            // identity. And an unenrolled key is never in the set, because
            // only the lookup below writes to it; such a peer falls through to
            // the same pre-msg2 close on `unknown device key`, so the two
            // outcomes are indistinguishable and this leaks nothing the
            // existing refusal did not.
            //
            // Before the registry read deliberately: the whole point is that a
            // repeat costs the server nothing. The refusal sentence itself is
            // untouched — the first attempt is never in the set, so it always
            // gets the full handshake and the message.
            if !version_ok && app.refusals.is_recent(&remote, std::time::Instant::now()) {
                let _ = socket.send(Message::Close(None)).await;
                anyhow::bail!(
                    "closing a repeat resume from protocol version {client_v} before msg2"
                );
            }
            // Read-only; guarded anyway for consistency (trivial cost) —
            // does not need to be atomic with any write.
            let device = {
                let _guard = app.registry_lock.lock().await;
                let reg = Registry::load_or_create(&app.registry_path)?;
                reg.by_noise_pub(&remote)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown device key; refusing resume"))?
            };
            socket.send(Message::Binary(hs.write()?)).await?;
            let mut session = hs.into_session()?;
            // After the lookup above, for the same reason pairing checks after
            // proof-of-possession: the refusal is for an enrolled phone whose
            // app is stale, not an answer owed to whoever opens a socket.
            if !version_ok {
                // Noted only now, after the registry resolved this key to an
                // enrolled device: that is what keeps the set bounded by
                // enrolment rather than by whatever a sender chooses to hold.
                // The pairing arm above notes nothing for the same reason — a
                // refused pairing enrols nobody, and pairing is a one-shot the
                // operator starts, not a loop the app retries.
                app.refusals.note(&remote, std::time::Instant::now());
                refuse_version(socket, &mut session, client_v).await?;
                anyhow::bail!("refused resume from protocol version {client_v}");
            }
            Ok(Handshaken::Ready(device, session))
        }
    }
}

/// The registry's current record for a device a pairing session enrolled, or
/// `None` when the key is no longer enrolled or now names another identity.
/// The record is read fresh, never the copy taken at approval.
pub fn confirm_paired(reg: &Registry, noise_pub: &[u8], paired: &Device) -> Option<Device> {
    reg.by_noise_pub(noise_pub)
        .filter(|d| d.device_id == paired.device_id && d.sign_pub == paired.sign_pub)
        .cloned()
}

/// Tells a code-pairing phone why it will not be paired, then hangs up.
async fn refuse_pairing(socket: &mut WebSocket, session: &mut Session, reason: PairRefusal) {
    let _ = send_encrypted(socket, session, &ServerMsg::PairRefused { reason }).await;
    let _ = socket.send(Message::Close(None)).await;
}

/// Waits for the operator to approve a code-pairing request.
///
/// Bounded by the session's lifetime, and ended early by the phone hanging up
/// (the ticket is dropped with this frame, which withdraws the request so a
/// reloaded phone can submit again) or by the daemon stopping. Answers the
/// device when it was paired, and `None` when the connection is over.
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
        // Out of time: withdraw, and keep a `Paired` an approval sent in the
        // same instant rather than telling the phone it expired.
        Some(Err(_)) => ticket
            .withdraw()
            .unwrap_or(Decision::Refused(PairRefusal::Expired)),
        // Stopping. A device paired a moment ago is still told so before the
        // socket closes; anything else just closes.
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

/// Resolves when the peer has gone: a close, an error, or the end of the
/// stream. Anything else a waiting phone sends is ignored.
async fn until_closed(socket: &mut WebSocket) {
    // The phone must send nothing while it waits: a frame here would be read
    // and discarded, putting the two ends' Noise counters out of step.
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
    // Bound the whole handshake: a client that opens the socket and then
    // stalls (at Hello, msg1, or msg3) is dropped rather than held open.
    let handshaken =
        match tokio::time::timeout(app.handshake_timeout, handshake(&mut socket, &app, peer_ip))
            .await
        {
            Ok(res) => res?,
            Err(_) => anyhow::bail!("handshake timed out"),
        };
    // A code pairing waits for the operator after the handshake, never inside
    // its budget: typing a code takes longer than any handshake should. The
    // wait is bounded by the pairing session's own lifetime instead.
    let (device, mut session) = match handshaken {
        Handshaken::Ready(device, session) => (device, session),
        Handshaken::Awaiting(mut session, ticket) => {
            match await_approval(&mut socket, &mut session, ticket, &shutdown).await? {
                Some(device) => (device, session),
                None => return Ok(()),
            }
        }
    };
    // Immediately after the handshake resolved a device, and in a block of
    // its own: a `Registry` is a held file lock, and one carried across an
    // `.await` would hold it for as long as the connection lives.
    {
        let _guard = app.registry_lock.lock().await;
        // The invented address when a config asks for one, and the real one
        // otherwise. Not both: a stack that recorded the socket's own loopback
        // address over an invented one would undo the assignment on the very
        // next connection.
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
            // Not fatal. A device that connected is connected; failing the
            // session because the note could not be written would trade a
            // working tunnel for a bookkeeping entry.
            tracing::warn!(device = %device.device_id, error = %err, "could not note the tunnel address");
        }
    }
    // This connection's own id, for the answers routed to it rather than to
    // its device: `direct` reaches only a device's newest connection. Taken
    // before the session is built because the session tells the control plane
    // which connection opened an app.
    let conn = app.answers.next_id();
    // Whether this connection ever asked for an app. The control plane knows a
    // connection only by an open, so a goodbye from one that never opened
    // anything would tell it nothing, and would add a line to the link for
    // every pairing and every refused resume.
    let mut opened_app = false;
    let mut state = SessionState::new(device.clone(), app.nonces.clone())
        .for_connection(conn, app.tunel_origin.clone());
    let mut live = app.hub.lock().await.subscribe_live();
    // Subscribed before the loop and per connection, not per device: `direct`
    // below is keyed by device and `insert` replaces, so a phone holding two
    // open connections has only its newest reachable there — and a revoke that
    // closed one of two is a revoked phone still carrying a live session. Each
    // connection watches for its own id instead.
    let mut revoked_rx = app.revoked.subscribe();
    // Taken here rather than at the top of the function, and held until this
    // connection returns: it is what a stop waits on. A connection still
    // handshaking holds none, deliberately — it has no session to close
    // gracefully, and waiting out its handshake timeout would hold the whole
    // stop open for a client that never authenticated.
    let _open = shutdown.open_guard();
    let (direct_tx, mut direct_rx) = mpsc::channel::<ServerMsg>(64);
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
                                // Before the send, so an answer cannot arrive
                                // ahead of the route it is looked up by.
                                app.answers.stamp(&mut tc, conn, &direct_tx).await;
                                if let proto::link::TunToCp::TailRequest { device_id, channel, ask, tail, .. } = &tc {
                                    tracing::info!(%device_id, channel, conn, ask, tail, "tail subscribe received");
                                }
                                app.cp_tx.send(tc).await?
                            }
                            // Same posture as `ToCp` just above: `updater_tx`
                            // always exists (`App::new` builds it whether or
                            // not a `card_socket` is configured), and its
                            // receiver is always drained — by `cardlink::run`
                            // onto card.sock, or by its logged-drop fallback
                            // when no updater is configured — so this send
                            // only errs if the whole process is shutting
                            // down, same as `cp_tx`.
                            Effect::ToUpdater(tc) => app.updater_tx.send(tc).await?,
                            // Answered from this daemon's own registry and
                            // sent to this connection alone. Never published:
                            // a listing of every enrolled device is state, not
                            // a record, and appending it to the control log
                            // would broadcast it to every device and give it a
                            // sequence it has no business occupying.
                            //
                            // The whole read is a block with no `.await` in
                            // it, because a `Registry` is a held cross-process
                            // file lock and one carried across a wait holds it
                            // for the length of that wait.
                            Effect::ListDevices { device_id } => {
                                let frame = {
                                    let _guard = app.registry_lock.lock().await;
                                    let reg = Registry::load_or_create(&app.registry_path)?;
                                    device_list_frame(reg.devices(), &device_id)
                                };
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                            // Answered from the registry like a listing, and
                            // to this connection alone. A success is the new
                            // listing, so the phone redraws from what was
                            // stored; other devices read it on their next ask.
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
                            // Carried out here rather than forwarded anywhere:
                            // the registry is this process's file and the root
                            // helper is dialled by this process. `payload` and
                            // `sig` go through untouched, because the helper
                            // re-verifies them itself and a re-encoded copy of
                            // the same value is different bytes.
                            //
                            // Awaited inline, so this connection reads nothing
                            // else while the helper is being asked. That is
                            // the honest shape: the operator is holding a
                            // spinner on this connection, `revoke::run` is
                            // bounded by its own deadline, and the alternative
                            // — answering from a spawned task — would need the
                            // socket this loop owns.
                            Effect::Revoke { requester, target, nonce, payload, sig } => {
                                let outcome = crate::revoke::run(&app, &requester, &target, &payload, &sig).await;
                                tracing::info!(%requester, %target, ?outcome, "a revoke was asked for");
                                let frame = revoke_ack_frame(&nonce, &target, &outcome);
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                            Effect::SetPush { device_id, subscription } => {
                                // Refuse to persist a subscription whose endpoint
                                // isn't the Apple Web Push host — an enrolled but
                                // malicious client must not be able to store an
                                // SSRF target for the daemon to POST to later.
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
                                // Everything this arm needs to send is computed
                                // as an owned value inside the critical section
                                // and the lock dropped before the send, for the
                                // same reason pairing does it: a stalled client
                                // must not hold the registry lock that other
                                // connections' writes are waiting on.
                                let stored = {
                                    let _guard = app.registry_lock.lock().await;
                                    let mut reg = Registry::load_or_create(&app.registry_path)?;
                                    if let Err(e) = reg.set_notify(&device_id, &model_id, on) {
                                        tracing::warn!(%device_id, %model_id, error = %e, "failed to store notification choice");
                                    }
                                    reg.notify_models(&device_id)
                                };
                                // Answer with what the registry holds rather
                                // than with what was asked for, in every case:
                                // a write that did not land would otherwise
                                // leave the phone showing a bell the server
                                // will never ring.
                                let frame = crate::session::notify_state_frame(&stored);
                                send_encrypted(&mut socket, &mut session, &ServerMsg::Frame { frame }).await?;
                            }
                        }
                    }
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
                // The daemon is stopping. An upgraded WebSocket has nothing
                // in it that ends by itself — no request completes, no
                // keep-alive expires — so a drain that only waited would wait
                // for ever and a process that only exited would reset every
                // phone. Closed the way a revoke closes one, and for the same
                // reason: an app left holding a socket the server will never
                // answer on has to time out before it reconnects.
                () = shutdown.clone().fired() => {
                    let _ = socket.send(Message::Close(None)).await;
                    tracing::info!(device = %device.device_id, "closing a connection because the daemon is stopping");
                    return Ok(());
                }
                // The third step of a revoke, on the connection being taken
                // away. The device is told nothing: its identity is already
                // out of the registry, so what it sees is an ordinary drop and
                // an ordinary reconnect that does not complete — deliberately
                // not a sentence, which would be a sentence only a revoked
                // phone ever reads.
                revoked = revoked_rx.recv() => {
                    match revoked {
                        Ok(id) if id == device.device_id => {
                            // Closed rather than dropped, so the app is not
                            // left holding a socket the server will never
                            // answer on.
                            let _ = socket.send(Message::Close(None)).await;
                            tracing::info!(device = %device.device_id, "closing a revoked device's connection");
                            return Ok(());
                        }
                        Ok(_) => {}
                        // Lagging means ids were dropped, and one of them may
                        // have been this device's own — so the question is
                        // asked of the registry instead of assumed either way.
                        // Absence from it is the whole of what a revoke leaves
                        // behind, which is why this can be answered at all.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let still_enrolled = {
                                let _guard = app.registry_lock.lock().await;
                                Registry::load_or_create(&app.registry_path)
                                    .map(|reg| reg.device(&device.device_id).is_some())
                                    // A registry that will not open says
                                    // nothing about this device, and hanging
                                    // up on a phone because a file was briefly
                                    // unreadable is the worse of the two
                                    // mistakes: the next handshake re-reads it.
                                    .unwrap_or(true)
                            };
                            if !still_enrolled {
                                let _ = socket.send(Message::Close(None)).await;
                                tracing::info!(device = %device.device_id, "closing a connection whose device is no longer enrolled");
                                return Ok(());
                            }
                        }
                        // Unreachable while this connection holds an `App`,
                        // which owns the sender. Answered as an end rather
                        // than ignored, because a closed channel returns
                        // immediately for ever and ignoring it would spin this
                        // loop at the speed of the scheduler.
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
    // Told to the control plane whatever way the connection ended, so an app
    // this connection opened can be stopped once its grace has passed. The
    // grace only starts when this message arrives, so a lost one leaves the
    // app running while the link stays up: it waits for room in the queue,
    // like every other message this task sends, for at most
    // `CONNECTION_GONE_SEND_TIMEOUT`.
    if opened_app {
        tell_connection_gone(&app.cp_tx, conn, CONNECTION_GONE_SEND_TIMEOUT).await;
    }
    result
}

/// The connection task's ceiling on how long its exit waits for the control
/// plane's queue to take `ConnectionGone`. It bounds only this task: a control
/// plane link that is down or wedged must not hold a closed connection open
/// for ever. On expiry the message is logged as lost, and the app the
/// connection opened keeps running until it is stopped some other way.
const CONNECTION_GONE_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Tells the control plane that connection `conn` closed, waiting for queue
/// room for at most `limit`. Never drops the message while the queue is merely
/// full, because the control plane starts the app's grace period from it.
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

    /// A full queue delays `ConnectionGone`, it does not drop it.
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
        // The queue is full, so the notice cannot have been delivered yet.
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

    /// A queue that never drains cannot hold the connection task for ever.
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

    /// Enrols a device and hands back its id — the shape a pairing leaves
    /// behind, minus the handshake.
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

    /// The property the whole knob turns on: an address belongs to the record
    /// it was given to. A scheme that numbered by position in the list would
    /// pass everything above and still move the survivor onto the removed
    /// device's address here — where a revoke then reads as `peer-shared`
    /// against a collision no real server produces.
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

        // Asked again, as every later connection does. The stored value is
        // what a device keeps.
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

    /// The backstop answers with the registry's record, not the approval-time
    /// copy, and nothing for a key that is no longer enrolled.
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

    /// The base is a prefix, and a config may or may not have written the dot.
    #[test]
    fn a_base_spelled_without_its_trailing_dot_assigns_the_same_address() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let id = enrol(&path, "one");
        note_test_connection(&path, &id, "10.99.0", "10.7.0", 1_700_000_000_000).unwrap();
        assert_eq!(address_of(&path, &id).as_deref(), Some("10.99.0.2"));
    }
}

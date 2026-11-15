use crate::app::App;
use proto::link::{CpToTun, TunToCp};
use proto::payload::ServerPayload as _;
use proto::update::UPDATE;
use proto::wire::ServerMsg;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Serializes `msg` as a JSONL line and writes it to the control-plane
/// socket. A message that cannot be serialized is dropped (retrying would
/// not help); a write failure is surfaced as `Err` so the caller can retain
/// the message and retry once the control plane reconnects.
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
    // A message popped from cp_rx that fails to write must not be lost: it
    // is held here and retried against the next connection before anything
    // new is read off cp_rx, preserving delivery order across a cp restart.
    let mut pending: Option<TunToCp> = None;
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };

        // Checked before `pending` is touched: a refused connection is not
        // the control plane, so it must not consume a message held for the
        // real one's next attempt.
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

/// The one channel the forgeable control-plane link must never put a frame
/// on. Its only legitimate producer is this daemon's own `cardlink` client,
/// talking to the root updater over a socket a resident cannot open; a frame
/// arriving here claiming to be on `update` is, by construction, not that.
fn is_update_channel(channel: &str) -> bool {
    channel == UPDATE
}

/// Records that `cplink` refused something on the control-plane link —
/// either a message `handle_cp` fenced or a connection `run_unix` refused at
/// accept — by bumping the counter a test (or, eventually, an operational
/// check) can read. Callers log at `error` rather than `warn` beside every
/// call: this is not an ordinary operational condition, it is traffic on the
/// forgeable cp link that could not have come from the real control plane's
/// own honest code path. See [`App::cp_link_refusals`]'s doc comment for
/// what this does and does not make visible to the operator.
fn note_cp_link_refusal(app: &Arc<App>) {
    app.cp_link_refusals
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Every arm below with an outer `channel` field also carries at least one
/// [`proto::frame::Frame`] with its own `channel` field, and requires the two
/// to agree before checking either against `update`. That equality check is
/// the load-bearing half. `Hub::ingest`, `relay_tail` and the phone's own
/// routing and caching all key off a *frame's own* `channel` field, never off
/// the outer one — `tunel_cp::daemon::outbox::publish` (the only honest
/// producer) always sets them equal, but a forger sends whatever it likes.
/// Checking only the outer field, as an earlier version of this match did,
/// left the field that actually matters everywhere downstream unchecked.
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
            // The activity map is this daemon's only news that a resident has
            // gone, and a notification opt-in naming one that has is a key
            // held for the life of an enrolment against nothing at all. Read
            // before the ingest because that consumes the frame; done under
            // `registry_lock` in a block of its own, so the file work never
            // overlaps the hub lock every device's live stream waits on.
            //
            // Only on a change: the control plane publishes the map when its
            // bytes move, and `prune_notify` writes only when it actually
            // removes something, so the common case costs one read of a small
            // file. Failures are logged and nothing else — a registry this
            // daemon cannot open is a much louder problem than a stale opt-in,
            // and dropping the map over it would blank every phone's session
            // list.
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
            // try_send (rather than send) keeps one slow/full client from
            // head-of-line-blocking all cp processing.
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
            // On its own task, like `Notify` above and for the same reason: a
            // tail is many messages where a `History` reply is one, and
            // awaiting them here would let a single phone that is slow to read
            // stall every other device's cp traffic behind it.
            tokio::spawn(relay_tail(tx, channel, frames, missing_from, missing_to));
        }
        CpToTun::Direct { device_id, frame } => {
            // `Direct` carries no separate outer channel field to disagree
            // with — `frame.channel` is the only one there is — so there is
            // no mismatch to check here, only the value itself.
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
            // The frame is built here rather than carried, so the channel is
            // this daemon's choice and not the sender's: there is nothing for
            // the `update` fence to check because nothing on this path can
            // name a channel at all.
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
        // The app's public port is listened on before the phone is told the
        // origin, so the frame it then loads has something to reach.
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
                // The phone is told in the refusal's own words, and the
                // control plane is told so it can stop an app nobody can
                // reach. `try_send`: this runs inside the loop that drains
                // `cp_rx`, so waiting on a full channel would wait for ever.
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
            // `Notify` carries no channel field, so it cannot name `update`
            // and there is nothing here to fence — confirmed rather than
            // assumed: see `proto::link::CpToTun::Notify`.
            tokio::spawn(notify_from_cp(app.clone(), device_id, model_id, kind));
        }
    }
}

/// Delivers an app answer to the connection that asked, found by the nonce its
/// `open_app` carried. Dropped when that connection is gone or is not the one
/// the control plane named: another connection of the same device has no
/// pending open to match it against, and a device's newest connection is not
/// the opener.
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

/// Kernel-supplied identity of the process on the other end of `stream`,
/// read via `SO_PEERCRED`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerCred {
    pub(crate) pid: i32,
    uid: u32,
}

/// Distinct from `tunel_cp::launcher::Peer::of`, which authenticates a
/// resident's adapter connection against the *operator's own* user manager —
/// that pattern does not transfer to this socket. `tunneld` runs as its own
/// system account and cannot query the operator's manager at all, and even if
/// it could, that manager is attacker-controlled in this threat model: a
/// resident that has taken it over can make it answer anything.
/// `check_cp_peer`, below, reads `/proc/<pid>/cgroup` instead — a kernel
/// record, not something read back through the compromised manager. The uid
/// is carried through so a refusal can name it: nothing here requires the
/// peer to be the operator's own uid, only that its cgroup names the
/// configured unit, so the uid is worth logging even though this function
/// does not act on it.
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

/// Whether any `:`-delimited cgroup-file line's path names `unit` as a whole
/// `/`-separated segment — never as a mere substring.
///
/// Deliberately a copy of `tunel_cp::launcher::cgroup_names_unit`
/// (`crates/tunel-cp/src/launcher.rs`), not a shared import: `tunneld` does
/// not depend on `tunel-cp` (the two run as different system accounts, and
/// that separation is intentional), so pulling in the whole crate for four
/// lines would be a heavier coupling than duplicating them. If this ever
/// drifts from its original, that is a bug to fix by resyncing the copy, not
/// a reason to add the dependency.
fn cgroup_names_unit(cgroup: &str, unit: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        path.split('/').any(|segment| segment == unit)
    })
}

/// Refuses a control-plane connection whose peer's cgroup, read through
/// `cgroup_reader`, does not name `unit` as a whole path segment (production
/// value: `"tunel-cp.service"`). `cgroup_reader` stands in for
/// `/proc/<pid>/cgroup` so a test can drive this against a real
/// `SO_PEERCRED`-sampled pid without needing that pid's actual cgroup to say
/// anything in particular.
///
/// **Segment equality, not substring containment.** A cgroup path like
/// `resident-tunel-cp.service-x.service` *contains* `tunel-cp.service` as a
/// substring while naming a completely different unit; a naive
/// `cgroup.contains(unit)` comparison would accept it. `unit` itself is
/// therefore also rejected outright if it is empty — `cgroup_names_unit`
/// would otherwise treat the leading empty segment every absolute cgroup path
/// begins with (`"/foo/bar".split('/')` yields `["", "foo", "bar"]`) as a
/// match for an empty configured unit, accepting every peer. `PeerCheck`'s
/// own `Deserialize` already refuses `cp_peer_check = ""` at load for the
/// same reason; this is the belt this function wears under that suspenders,
/// since nothing stops a future caller from reaching `check_cp_peer` some
/// other way.
///
/// **This raises the bar; it does not close the hole this module exists to
/// narrow.** Every resident runs under the operator's own uid, which is why
/// this socket is reachable at all — uid alone was already not a boundary. A
/// cgroup name is harder to fake than a uid, but not impossible for a process
/// running as the operator: it can `systemctl --user stop tunel-cp` and then
/// `systemd-run --user --unit=tunel-cp.service …` a unit of its own, whose
/// cgroup then satisfies this exact check. So what this establishes is
/// narrower than it sounds — a resident must actively displace the real
/// control plane, not merely open a socket — and the complete answer is the
/// deferred resident sandbox, not this check.
///
/// **It also does not defeat pid reuse between the accept and this read.**
/// `verify_resident_peer` (`tunel-cp/src/launcher.rs`) samples a start-time
/// bound to prove the pid `SO_PEERCRED` named has not since been recycled by
/// the kernel. This check takes no such sample: closing that gap would only
/// matter if the cgroup-name check were itself a boundary, and the residual
/// above already concedes it is not one. A resident able to relaunch the pid
/// this daemon is about to read as `tunel-cp.service`'s own main process is
/// already the "actively displace the real control plane" case the residual
/// names, not a new one this omission opens.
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

/// The cgroup reader `run_unix` is given outside tests: verbatim
/// `/proc/<pid>/cgroup`.
pub fn read_proc_cgroup(pid: i32) -> std::io::Result<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
}

/// Sends a store-served tail to one device: the marker for what it leaves out
/// first, then the records themselves, then `TailComplete`.
///
/// `TailComplete` goes last and goes always, an empty tail included: it is the
/// only message an empty channel's answer produces, and without it the app
/// cannot tell "answered, and nothing there" from an answer that never came.
///
/// **The records go as `ServerMsg::Frame`, never as `ServerMsg::History`.** A
/// `History` message is the answer to a range request, and the app advances its
/// gap marker by the highest sequence one carries. A tail's sequences are the
/// *newest* in the channel, so an app handed these as history would read them
/// as proof that the older span had been filled, and close the marker over
/// every record it has never seen — leaving no way to ask for them again.
///
/// `send` rather than the `try_send` a `History` reply uses: the direct channel
/// holds 64 messages, so a tail longer than that would lose most of itself to a
/// full queue and leave the phone a transcript with holes in it that nothing
/// marks. A closed channel means the device is gone and ends the relay.
///
/// Pulled out as its own function rather than inlined in the `tokio::spawn`
/// block so a test can call it directly and await it.
#[doc(hidden)]
pub async fn relay_tail(
    tx: mpsc::Sender<ServerMsg>,
    channel: String,
    frames: Vec<proto::frame::Frame>,
    missing_from: u64,
    missing_to: u64,
) {
    // Ahead of the records, because the app keeps one marker per channel and
    // draws whichever span arrived last. It infers a span of its own from the
    // first frame whose sequence outruns what it holds, and that inference is
    // the coarser of the two — it cannot know where the channel begins.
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

/// Where a `History` answer goes: the connection that asked, when the answer
/// names its ask, and the device's newest connection when it names none —
/// which is what an older control plane writes.
///
/// A named ask whose route is gone is not sent to the device route instead:
/// the connection that asked has closed, and another one has no request
/// waiting for this answer.
async fn answer_route(app: &App, device_id: &str, ask: u64) -> Option<mpsc::Sender<ServerMsg>> {
    if ask != 0 {
        return app
            .answers
            .take_ask(device_id, ask)
            .await
            .map(|asker| asker.tx);
    }
    // Cloned out before sending: holding the direct-map lock across a send
    // would let one slow client stall the daemon.
    app.direct.lock().await.get(device_id).cloned()
}

/// Sends one frame to one device and to no other. Dictation is narrower: it
/// returns to the exact connection that registered the request. So does an
/// answer this daemon routed: a usage answer goes to every connection waiting
/// for one, and an answer carrying a nonce to the connection that sent it. A
/// `request_refused` first looks for the refusal route its command left, so it
/// reaches the sender of a command whose acknowledgement is published.
///
/// The answer path for a reply that belongs to the phone that asked for it and
/// has no business in the operator's trace — see [`CpToTun::Direct`] for why
/// `Deliver` is not that path.
///
/// `try_send` rather than the `send` `relay_tail` uses, matching the `History`
/// reply instead: this is a single message answering a question one device
/// asked, so a full or closed direct channel costs one answer that can be asked
/// for again, where awaiting here would let one phone slow to read stall every
/// other device's cp traffic behind it. A missing dictation route never falls
/// back to the device route: that would deliver it to another tab. An answer
/// whose route is not here — one nobody routed, or an older client that sent
/// no nonce — falls back to the device route, as it always went.
///
/// Takes the direct map rather than the whole `App`, so the property that
/// matters — the frame reaches the device named and no other — can be
/// exercised against a map with two devices in it rather than a standing
/// daemon.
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
        // Never fall back to the device's newest connection: another tab has
        // no matching pending request and would silently discard this result.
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
    // A refusal goes back to the connection that sent the command it names,
    // which is the one route a published command leaves. Only a refusal reads
    // that map, so no other frame naming the same nonce can be steered by it.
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
    // Clone the sender out before sending, like the `History` arm: holding the
    // direct-map lock across a send would let one client stall the daemon.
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

/// The `preview_ready` a minted capability becomes, or `None` when there is no
/// capability in it.
///
/// `seq: 0`, for the reason every direct answer carries: nothing stores this
/// frame, so no sequence would mean anything, and a placeholder above the
/// channel's real high-water mark announces a gap that is not there.
///
/// The empty-token and kind checks are `PreviewReady`'s own, not a second
/// opinion written here. A token is what the phone puts in a URL; an empty one
/// builds `preview/`, which is a request for something else entirely, and a
/// kind other than `pdf` is one the app refuses — so the frame is not built
/// at all rather than sent for the app to discard.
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

/// What the `Notify` arm above hands to `push::dispatch`. Pulled out as its
/// own function, rather than inlined in the `tokio::spawn` block, for two
/// reasons: it is the one place that maps `CpToTun::Notify`'s two
/// `Option<String>` fields onto `push::NotifyScope`'s two same-typed fields,
/// which is exactly the mapping a review caught swapped once already; and a
/// test can call it directly and await it, where the spawned block above
/// cannot be awaited from outside `handle_cp` at all.
#[doc(hidden)]
pub async fn notify_from_cp(
    app: Arc<App>,
    device_id: Option<String>,
    model_id: Option<String>,
    kind: String,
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

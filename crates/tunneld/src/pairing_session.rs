//! Pairing by a code the phone shows and the operator types at the computer.
//!
//! A root terminal (`tunneld add-device`, over `admin.sock`) opens a session
//! naming the one tunnel address the new device was given. While it is open, a
//! phone on that address may submit its keys and a random code over `/ws`; the
//! operator reads the code off the phone and types it, and the request whose
//! code matches is enrolled under the session's name.
//!
//! What this module holds is the whole of the state, and every guard on it:
//!
//! - one session at a time, and one pending request in it;
//! - a request is accepted only from the session's peer address, only while
//!   the session is open, and only in the session it arrived in;
//! - at most [`PAIR_REQUEST_LIMIT`] submissions per session, counted only for
//!   requests from the session's peer, so another peer cannot spend them;
//! - [`APPROVAL_TRIES`] codes typed at the terminal, after which the session
//!   closes and the code is void;
//! - the code is compared exactly, and an approval is used once;
//! - a pending request is dropped when its connection closes, which is a
//!   [`Ticket`] being dropped.
//!
//! The code is a probabilistic check, not proof that the operator saw the
//! phone: what makes it sufficient is that only the session's peer can submit,
//! only a few times, and only while root is typing.
//!
//! Approval and close take the same lock and each reports the outcome that
//! won, so a close racing an approval can never report "cancelled" over a
//! device that has just been enrolled.

use crate::registry::Device;
use proto::wire::PairRefusal;
use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// How many requests one session accepts from its peer, in total.
pub const PAIR_REQUEST_LIMIT: u32 = 5;

/// How many codes the operator may type for one session before it closes.
pub const APPROVAL_TRIES: u32 = 3;

/// The longest a session may be opened for. A bound on how long a typed code
/// can stay meaningful, not a figure anything waits out.
pub const MAX_SESSION_TTL: Duration = Duration::from_secs(60 * 60);

/// How many finished pairings are remembered so a late close still learns that
/// its session paired. Only the newest few are useful: a close follows its own
/// approval by moments.
const PAIRED_MEMORY: usize = 16;

/// What the waiting connection is told.
#[derive(Debug)]
pub enum Decision {
    /// Enrolled. The connection goes on as that device.
    Paired(Device),
    /// Not enrolled, with the word the phone shows a sentence for.
    Refused(PairRefusal),
}

/// The keys and code a phone submitted. `noise_pub` comes from the handshake
/// itself, never from the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub noise_pub: Vec<u8>,
    pub sign_pub: String,
    pub code: String,
}

/// Why `open_pairing` was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRefusal {
    /// Another session is open and has neither paired nor expired.
    Busy,
    /// The address is not a device's address on the tunnel subnet.
    BadPeer,
    /// The name is blank or longer than `DEVICE_NAME_MAX` once trimmed.
    BadName,
    /// The lifetime is zero or above [`MAX_SESSION_TTL`].
    BadTtl,
}

impl OpenRefusal {
    pub fn as_wire(self) -> &'static str {
        match self {
            OpenRefusal::Busy => "busy",
            OpenRefusal::BadPeer => "bad_peer",
            OpenRefusal::BadName => "bad_name",
            OpenRefusal::BadTtl => "bad_ttl",
        }
    }
}

/// What `approve_pairing` answers.
#[derive(Debug, PartialEq, Eq)]
pub enum ApproveOutcome {
    Paired {
        device_id: String,
    },
    WrongCode {
        tries_left: u32,
    },
    /// The session is open and no request is waiting yet: the phone has not
    /// submitted, or withdrew. Asking again later can succeed.
    NoRequest,
    /// The session is over: unknown, expired, closed, out of tries, or
    /// already used. Asking again can never succeed.
    NoSession,
    /// The code matched and the registry refused the keys. The request is
    /// consumed and the phone is told the session ended.
    EnrolFailed(String),
}

/// What `close_pairing` answers.
#[derive(Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Cancelled,
    AlreadyPaired { device_id: String },
}

/// What a test or a log line may read about the open session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u64,
    pub submissions: u32,
    pub tries_left: u32,
    pub pending: bool,
    pub paired: bool,
}

struct Pending {
    request_no: u64,
    request: Request,
    from: IpAddr,
    reply: oneshot::Sender<Decision>,
}

struct Open {
    id: String,
    generation: u64,
    peer: IpAddr,
    name: String,
    deadline: Instant,
    submissions: u32,
    tries_left: u32,
    pending: Option<Pending>,
    paired: Option<String>,
    /// The device this session enrolled and the keys it was enrolled with,
    /// so a phone that missed its `Paired` and asks again with the same keys
    /// is told it paired rather than refused.
    paired_device: Option<(Device, Vec<u8>, String)>,
}

impl Open {
    fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    /// Tells a waiting connection why it will never be paired, and forgets it.
    fn release(&mut self, reason: PairRefusal) {
        if let Some(p) = self.pending.take() {
            let _ = p.reply.send(Decision::Refused(reason));
        }
    }
}

#[derive(Default)]
struct Inner {
    generation: u64,
    request_no: u64,
    open: Option<Open>,
    paired: VecDeque<(String, String)>,
}

impl Inner {
    /// Ends a session whose time has run out, unless it paired: a paired
    /// session stays until it is closed, so the close reports the pairing.
    fn expire(&mut self, now: Instant) {
        let gone = self
            .open
            .as_ref()
            .is_some_and(|o| o.paired.is_none() && o.expired(now));
        if gone {
            if let Some(mut open) = self.open.take() {
                open.release(PairRefusal::Expired);
            }
        }
    }

    fn remember_paired(&mut self, session: String, device_id: String) {
        if self.paired.len() == PAIRED_MEMORY {
            self.paired.pop_front();
        }
        self.paired.push_back((session, device_id));
    }
}

/// The daemon's pairing sessions. Cheap to clone; every clone is the same state.
#[derive(Clone, Default)]
pub struct PairingSessions {
    inner: Arc<Mutex<Inner>>,
}

/// A submitted request's place in its session.
///
/// **Dropping it withdraws the request**, which is how a closed connection
/// stops holding the session: a reloaded phone, with the same keys and a new
/// code, can then submit again. The withdrawal names the generation and the
/// request number, so a ticket from an older session or an older request never
/// touches a newer one.
pub struct Ticket {
    sessions: Arc<Mutex<Inner>>,
    generation: u64,
    request_no: u64,
    deadline: Instant,
    reply: oneshot::Receiver<Decision>,
}

impl Ticket {
    /// When the session this request belongs to runs out.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Withdraws the request, as dropping the ticket does, and answers any
    /// decision that was already sent. Under the session lock an approval
    /// either took the request (and its decision is waiting here) or never
    /// will, so a `Paired` that raced a timeout or a stop is never lost.
    pub fn withdraw(&mut self) -> Option<Decision> {
        withdraw(&self.sessions, self.generation, self.request_no);
        self.reply.try_recv().ok()
    }

    /// Waits for the operator's decision. A session that ended without one
    /// (closed, replaced) reads as `expired`.
    pub async fn decision(&mut self) -> Decision {
        (&mut self.reply)
            .await
            .unwrap_or(Decision::Refused(PairRefusal::Expired))
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        withdraw(&self.sessions, self.generation, self.request_no);
    }
}

/// Removes request `request_no` of session `generation` if it is still the
/// pending one, and touches nothing else.
fn withdraw(sessions: &Mutex<Inner>, generation: u64, request_no: u64) {
    let mut inner = lock(sessions);
    if let Some(open) = inner.open.as_mut() {
        if open.generation == generation
            && open
                .pending
                .as_ref()
                .is_some_and(|p| p.request_no == request_no)
        {
            open.pending = None;
        }
    }
}

/// What a submission became.
#[derive(Debug)]
pub enum Submitted {
    /// Waiting for the operator.
    Waiting(Ticket),
    /// The session already enrolled exactly these keys from this peer: the
    /// phone missed its `Paired` and is told now.
    AlreadyPaired(Device),
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("generation", &self.generation)
            .field("request_no", &self.request_no)
            .finish()
    }
}

/// A poisoned lock is still the state: every mutation here completes before
/// anything can panic, so the data is never half-written.
fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// IPv4 written as IPv6 (`::ffff:10.7.0.5`) is the same peer.
fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// Whether `ip` is a device's address under `<subnet_base>.0/24`: not the
/// network, not the server's own `.1`, not broadcast.
pub fn is_device_address(ip: IpAddr, subnet_base: &str) -> bool {
    let text = canonical(ip).to_string();
    let Some(host) = text
        .strip_prefix(subnet_base.trim_end_matches('.'))
        .and_then(|rest| rest.strip_prefix('.'))
    else {
        return false;
    };
    matches!(host.parse::<u8>(), Ok(2..=254))
}

impl PairingSessions {
    /// Opens a session for one peer. Refused while another session is open
    /// and has neither paired nor expired; one that has is replaced.
    pub fn open(
        &self,
        peer: IpAddr,
        name: &str,
        ttl: Duration,
        subnet_base: &str,
        now: Instant,
    ) -> Result<String, OpenRefusal> {
        if !is_device_address(peer, subnet_base) {
            return Err(OpenRefusal::BadPeer);
        }
        let name = name.trim();
        if name.is_empty() || name.chars().count() > proto::payload::DEVICE_NAME_MAX {
            return Err(OpenRefusal::BadName);
        }
        if ttl.is_zero() || ttl > MAX_SESSION_TTL {
            return Err(OpenRefusal::BadTtl);
        }
        let mut inner = lock(&self.inner);
        inner.expire(now);
        if inner.open.as_ref().is_some_and(|o| o.paired.is_none()) {
            return Err(OpenRefusal::Busy);
        }
        if let Some(old) = inner.open.take() {
            if let Some(device_id) = old.paired {
                inner.remember_paired(old.id, device_id);
            }
        }
        let mut raw = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        let id = hex::encode(raw);
        inner.generation += 1;
        let generation = inner.generation;
        inner.open = Some(Open {
            id: id.clone(),
            generation,
            peer: canonical(peer),
            name: name.to_string(),
            deadline: now + ttl,
            submissions: 0,
            tries_left: APPROVAL_TRIES,
            pending: None,
            paired: None,
            paired_device: None,
        });
        Ok(id)
    }

    /// The generation of the session a request arriving now belongs to, or
    /// `None` when no session would take one. Read when the request's
    /// connection says hello, and handed back to [`Self::submit`].
    pub fn generation(&self, now: Instant) -> Option<u64> {
        let mut inner = lock(&self.inner);
        inner.expire(now);
        // A paired session still answers, so the phone that paired and missed
        // the answer can reach the backstop in `submit`.
        inner.open.as_ref().map(|o| o.generation)
    }

    /// Submits a request from `from`.
    ///
    /// The peer is checked first, so an address other than the session's
    /// reads `wrong_peer` whatever state the session is in. `arrived_in` is
    /// what [`Self::generation`] answered when the connection began; a
    /// request that began under another session, or under none, does not
    /// enter this one. `loopback_is_peer` is the test seam: set only when the
    /// daemon was configured with `test_tunnel_address_base`, where every
    /// phone connects from loopback. Everywhere else a loopback source is a
    /// host process and is refused like any other wrong peer.
    ///
    /// `AlreadyPaired` carries the device as it was enrolled. The caller must
    /// confirm it against the registry before treating it as a session.
    pub fn submit(
        &self,
        arrived_in: Option<u64>,
        from: IpAddr,
        loopback_is_peer: bool,
        request: Request,
        now: Instant,
    ) -> Result<Submitted, PairRefusal> {
        let mut inner = lock(&self.inner);
        inner.expire(now);
        let request_no = inner.request_no + 1;
        let Some(open) = inner.open.as_mut() else {
            return Err(match arrived_in {
                None => PairRefusal::NoSession,
                Some(_) => PairRefusal::Expired,
            });
        };
        let from = canonical(from);
        let is_peer = from == open.peer || (loopback_is_peer && from.is_loopback());
        if !is_peer {
            return Err(PairRefusal::WrongPeer);
        }
        let Some(arrived_in) = arrived_in else {
            return Err(PairRefusal::NoSession);
        };
        if open.generation != arrived_in {
            return Err(PairRefusal::Expired);
        }
        if open.paired.is_some() {
            // Only within the session's original lifetime: a paired session
            // lingers until the desk closes it, and the backstop must not.
            return match &open.paired_device {
                Some((device, noise_pub, sign_pub))
                    if !open.expired(now)
                        && *noise_pub == request.noise_pub
                        && *sign_pub == request.sign_pub =>
                {
                    Ok(Submitted::AlreadyPaired(device.clone()))
                }
                _ => Err(PairRefusal::Expired),
            };
        }
        if open.submissions >= PAIR_REQUEST_LIMIT {
            return Err(PairRefusal::Limit);
        }
        open.submissions += 1;
        if let Some(waiting) = open.pending.as_ref() {
            if waiting.request != request {
                return Err(PairRefusal::Busy);
            }
            // The same request again, from a second connection: the newer one
            // waits, and the older is told the slot is taken.
            open.release(PairRefusal::Busy);
        }
        let (tx, rx) = oneshot::channel();
        open.pending = Some(Pending {
            request_no,
            request,
            from,
            reply: tx,
        });
        let ticket = Ticket {
            sessions: self.inner.clone(),
            generation: open.generation,
            request_no,
            deadline: open.deadline,
            reply: rx,
        };
        inner.request_no = request_no;
        Ok(Submitted::Waiting(ticket))
    }

    /// The operator typed `code` for `session`.
    ///
    /// `enrol` runs inside this session's lock with the session's name, the
    /// request's keys and the address the request came from, so a close cannot slip
    /// between the match and the enrolment. The caller holds the registry
    /// lock around this call.
    pub fn approve(
        &self,
        session: &str,
        code: &str,
        now: Instant,
        enrol: impl FnOnce(&str, &Request, IpAddr) -> anyhow::Result<Device>,
    ) -> ApproveOutcome {
        let mut inner = lock(&self.inner);
        inner.expire(now);
        let Some(open) = inner.open.as_mut().filter(|o| o.id == session) else {
            return ApproveOutcome::NoSession;
        };
        if open.paired.is_some() {
            return ApproveOutcome::NoSession;
        }
        let Some(waiting) = open.pending.as_ref() else {
            return ApproveOutcome::NoRequest;
        };
        if waiting.request.code != code {
            open.tries_left = open.tries_left.saturating_sub(1);
            let tries_left = open.tries_left;
            if tries_left == 0 {
                if let Some(mut closed) = inner.open.take() {
                    closed.release(PairRefusal::Expired);
                }
            }
            return ApproveOutcome::WrongCode { tries_left };
        }
        let Some(waiting) = open.pending.take() else {
            return ApproveOutcome::NoRequest;
        };
        match enrol(&open.name, &waiting.request, waiting.from) {
            Ok(device) => {
                let device_id = device.device_id.clone();
                open.paired = Some(device_id.clone());
                open.paired_device = Some((
                    device.clone(),
                    waiting.request.noise_pub.clone(),
                    waiting.request.sign_pub.clone(),
                ));
                let _ = waiting.reply.send(Decision::Paired(device));
                ApproveOutcome::Paired { device_id }
            }
            Err(err) => {
                let _ = waiting.reply.send(Decision::Refused(PairRefusal::Expired));
                if let Some(mut closed) = inner.open.take() {
                    closed.release(PairRefusal::Expired);
                }
                ApproveOutcome::EnrolFailed(err.to_string())
            }
        }
    }

    /// The terminal is done with `session`, whatever happened. Reports a
    /// pairing that won the race, so the caller keeps that device's tunnel.
    pub fn close(&self, session: &str) -> CloseOutcome {
        let mut inner = lock(&self.inner);
        if inner.open.as_ref().is_some_and(|o| o.id == session) {
            if let Some(mut open) = inner.open.take() {
                if let Some(device_id) = open.paired.take() {
                    inner.remember_paired(open.id, device_id.clone());
                    return CloseOutcome::AlreadyPaired { device_id };
                }
                open.release(PairRefusal::Expired);
            }
            return CloseOutcome::Cancelled;
        }
        match inner.paired.iter().find(|(id, _)| id == session) {
            Some((_, device_id)) => CloseOutcome::AlreadyPaired {
                device_id: device_id.clone(),
            },
            None => CloseOutcome::Cancelled,
        }
    }

    /// The open session, if any, as plain values.
    pub fn snapshot(&self) -> Option<Snapshot> {
        let inner = lock(&self.inner);
        inner.open.as_ref().map(|o| Snapshot {
            generation: o.generation,
            submissions: o.submissions,
            tries_left: o.tries_left,
            pending: o.pending.is_some(),
            paired: o.paired.is_some(),
        })
    }
}

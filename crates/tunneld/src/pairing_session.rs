//! Desk root opens a pairing session over `admin.sock` with the new device's
//! tunnel address and name. The phone submits keys and a random code over
//! `/ws`. The operator types the displayed code to enrol the matching request.
//!
//! Permit one session and one pending request. Accept requests only from the
//! session's peer while that session is open, and bind them to the generation
//! captured when the connection began. Count only that peer's submissions
//! against `PAIR_REQUEST_LIMIT` so another peer cannot exhaust the budget.
//! Close after `APPROVAL_TRIES` incorrect codes. Compare codes exactly and
//! consume approvals once. Dropping a [`Ticket`] withdraws its pending request.
//!
//! The random code provides a probabilistic check, not proof of operator
//! observation. The peer restriction, submission limit and root-controlled
//! session lifetime bound attempts.
//!
//! Serialize approval and close with the same lock. A close racing successful
//! enrolment must report that pairing rather than cancellation, preventing
//! the desk caller from removing the newly enrolled device's tunnel.

use crate::registry::Device;
use proto::wire::PairRefusal;
use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub const PAIR_REQUEST_LIMIT: u32 = 5;

pub const APPROVAL_TRIES: u32 = 3;

/// The maximum lifetime of a pairing code. This limit is not a wait duration.
pub const MAX_SESSION_TTL: Duration = Duration::from_secs(60 * 60);

/// The number of recent pairing results retained so a late close still reports
/// successful enrolment. Close normally follows approval immediately.
const PAIRED_MEMORY: usize = 16;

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

#[derive(Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Cancelled,
    AlreadyPaired { device_id: String },
}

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
    /// The enrolled keys retained so a retry after a lost `Paired` response can
    /// return the enrolled device for the same key pair.
    paired_device: Option<(Device, Vec<u8>, String)>,
}

impl Open {
    fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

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
    /// The expiry check keeps a paired session until close so close reports
    /// enrolment even after the original deadline.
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

/// All clones share the same pairing state.
#[derive(Clone, Default)]
pub struct PairingSessions {
    inner: Arc<Mutex<Inner>>,
}

/// Dropping a ticket withdraws the pending request so a reloaded phone
/// can submit its keys with a new code. Match generation and request
/// number so an old ticket cannot withdraw a newer request or session.
pub struct Ticket {
    sessions: Arc<Mutex<Inner>>,
    generation: u64,
    request_no: u64,
    deadline: Instant,
    reply: oneshot::Receiver<Decision>,
}

impl Ticket {
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Withdrawal and approval use the session lock. Either approval has
    /// already consumed the request and sent its decision, or it cannot
    /// approve it. Return any sent decision so a timeout or stop racing
    /// `Paired` cannot discard successful enrolment.
    pub fn withdraw(&mut self) -> Option<Decision> {
        withdraw(&self.sessions, self.generation, self.request_no);
        self.reply.try_recv().ok()
    }

    /// A session closed or replaced without a decision returns `Expired`.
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

#[derive(Debug)]
pub enum Submitted {
    Waiting(Ticket),
    /// Return the enrolled device after a lost `Paired` response when the
    /// peer and keys match.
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

/// Recover the stored state after poisoning. Mutations complete before
/// operations that can panic, so recovery assumes no partial mutation.
fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The function treats an IPv4-mapped IPv6 address as the same peer as its IPv4
/// form.
fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// Only hosts 2 through 254 in the configured `/24` are device addresses.
/// Exclude the network, server and broadcast addresses.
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
    /// Refuse while an unpaired, unexpired session is open. Replace a paired
    /// or expired session.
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

    /// Capture the session generation when a connection begins and pass it
    /// back to [`Self::submit`], preventing admission into a later session.
    /// Return `None` when no session is open.
    pub fn generation(&self, now: Instant) -> Option<u64> {
        let mut inner = lock(&self.inner);
        inner.expire(now);
        // Include paired sessions so `submit` can answer a retry after a lost
        // `Paired` response.
        inner.open.as_ref().map(|o| o.generation)
    }

    /// Check the peer before generation or paired state, returning
    /// `WrongPeer` for other addresses when a session exists. Pass the
    /// connection's captured generation as `arrived_in` to prevent an old
    /// connection entering a new session.
    ///
    /// Enable `loopback_is_peer` only with `test_tunnel_address_base`, where
    /// local test phones all connect from loopback. Otherwise refuse
    /// loopback host processes as wrong peers.
    ///
    /// An `AlreadyPaired` device is the enrolment snapshot. The caller must
    /// recheck the registry before establishing an authenticated session.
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
            // Limit retry responses to the original lifetime even though the
            // paired session remains stored until desk closure.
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
            // On an identical request from another connection, retain the newer
            // connection and refuse the older one with `Busy`.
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

    /// Run `enrol` under the session lock so close cannot occur between code
    /// comparison and enrolment. Pass the session name, request keys and
    /// source address. The caller must hold the registry lock around this call.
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

    /// Closing reports an approval that completed before close so the desk
    /// caller retains that device's tunnel rather than cleaning it up as
    /// cancelled.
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

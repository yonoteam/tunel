//! Route control-plane answers to the requesting connection. A device may have
//! both an installed app and a Safari tab open. The device-level
//! [`crate::App::direct`] map reaches only the newest connection, where a reply
//! to the older connection's request would be discarded as unsolicited.
//! Uncorrelated answers retain device-level routing for compatibility.
//!
//! Correlation uses three forms:
//!
//! - Tail and range requests carry a daemon-generated `ask` id echoed in the reply.
//! - Nonce-routed requests, including reads, previews and launch-model queries,
//!   carry a device-generated nonce echoed in the reply.
//! - A usage check has no echoed token. The control plane runs one at a time
//!   and sends one answer to all requesting devices, so record every waiting
//!   connection for each device.
//!
//! Routes are in memory until answered or the requesting connection closes.
//! A request the control plane never answers, or answers only with a
//! refusal, would otherwise keep its answer route for the connection's whole
//! life. Bound the tail, range and nonce answer routes together per
//! connection by [`MAX_ANSWER_ROUTES_PER_CONN`], evicting the oldest first.
//! Every nonce-bearing forwarded command also records a refusal route, used
//! only for `request_refused`. Published acknowledgements such as `stop_ack`
//! need no direct answer route, but their refusals still need to reach the
//! connection that sent the command. A refusal sent to another connection
//! would be discarded while the requester waited for its deadline.
//!
//! Successful commands do not consume refusal routes. Bound them per
//! connection by [`MAX_REFUSAL_ROUTES_PER_CONN`], evicting the oldest first.
//! An evicted refusal route falls back to device-level routing.

use proto::command::{CommandKind, Direct};
use proto::frame::Frame;
use proto::link::TunToCp;
use proto::wire::ServerMsg;
use rand::{rngs::OsRng, RngCore};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, Mutex};

/// The limit bounds retained refusal routes even when commands succeed through
/// published acknowledgements and never consume a refusal route. The bound
/// assumes a phone has only a few commands in flight, so an evicted route
/// belongs to a command already answered through another route.
pub const MAX_REFUSAL_ROUTES_PER_CONN: usize = 64;

/// The limit bounds tail, range and nonce answer routes left behind by
/// requests that were refused or never answered. A phone keeps few requests
/// in flight: one read window, one path batch per resident, one page of a
/// walk or a found conversation, one tail per opened session. So the oldest
/// route past this many is almost certainly one whose request the phone
/// already ended at its own deadline. The limit is several times the refusal
/// bound because an evicted answer route costs more: a nonce answer falls
/// back to device-level routing, but an evicted tail or range answer is
/// dropped and its request ends at the phone's deadline. Each route holds a
/// sender clone and two short strings, so the bound keeps a connection's
/// routes to tens of kilobytes.
pub const MAX_ANSWER_ROUTES_PER_CONN: usize = 256;

#[derive(Clone)]
pub struct Asker {
    pub conn: u64,
    pub tx: mpsc::Sender<ServerMsg>,
    pub asked_at: std::time::Instant,
    /// Arrival order, which distinguishes requests recorded within one clock
    /// tick even when their `asked_at` timestamps are equal.
    order: u64,
}

struct AskRoute {
    device: String,
    asker: Asker,
    request: TunToCp,
    written: bool,
    /// The client's request id, echoed on the answer and never sent on.
    rid: Option<u64>,
}

#[derive(Default)]
struct Maps {
    /// The map retains each ask's originating device for cross-device
    /// validation.
    asks: HashMap<u64, AskRoute>,
    nonces: HashMap<(String, String), Asker>,
    /// The map keeps each connection at most once among a device's usage
    /// waiters.
    usage: HashMap<String, Vec<Asker>>,
    /// Evict by arrival order, which distinguishes requests recorded within
    /// one clock tick even when their `asked_at` timestamps are equal.
    refusals: HashMap<(String, String), (u64, Asker)>,
    refusal_order: u64,
    answer_order: u64,
}

#[derive(Default)]
pub struct AnswerRoutes {
    maps: Mutex<Maps>,
    /// Connection ids stay within this process. Ask ids can cross restarts and
    /// need the separate scheme in [`AnswerRoutes::fresh_ask`].
    conns: AtomicU64,
}

impl AnswerRoutes {
    pub fn next_id(&self) -> u64 {
        self.conns.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Choose a nonzero random id not held by a live route. The control plane
    /// retains its outbox while disconnected, so a reply can arrive after this
    /// daemon restarts. A restarted counter could reuse that reply's id for a
    /// new request, potentially routing the stale reply to another device.
    fn fresh_ask(live: &HashMap<u64, AskRoute>) -> u64 {
        loop {
            let ask = OsRng.next_u64();
            if ask != 0 && !live.contains_key(&ask) {
                return ask;
            }
        }
    }

    /// The method records the route before sending so a reply cannot arrive
    /// before its route exists. A `rid` given with a message that is not an
    /// ask is discarded.
    pub async fn stamp(
        &self,
        msg: &mut TunToCp,
        conn: u64,
        tx: &mpsc::Sender<ServerMsg>,
        rid: Option<u64>,
    ) {
        let mut maps = self.maps.lock().await;
        let asker = |maps: &mut Maps| {
            let order = maps.answer_order;
            maps.answer_order += 1;
            Asker {
                conn,
                tx: tx.clone(),
                asked_at: std::time::Instant::now(),
                order,
            }
        };
        if let TunToCp::Inbound { device_id, frame }
        | TunToCp::OpenApp {
            device_id, frame, ..
        } = &*msg
        {
            if let Some(nonce) = nonce_of(frame) {
                let refusal = asker(&mut maps);
                Self::stamp_refusal(&mut maps, device_id.clone(), nonce, refusal);
            }
        }
        match msg {
            TunToCp::TailRequest { device_id, ask, .. }
            | TunToCp::RangeRequest { device_id, ask, .. } => {
                let fresh = Self::fresh_ask(&maps.asks);
                *ask = fresh;
                let route = asker(&mut maps);
                let device = device_id.clone();
                maps.asks.insert(
                    fresh,
                    AskRoute {
                        device,
                        asker: route,
                        request: msg.clone(),
                        written: false,
                        rid,
                    },
                );
                Self::bound_answers(&mut maps, conn);
            }
            // Read routing from the command table so adding a direct answer does
            // not require updating a separate kind list.
            TunToCp::Inbound { device_id, frame } => {
                match CommandKind::from_wire(&frame.kind).and_then(|kind| kind.spec().direct) {
                    Some(Direct::ByNonce) => {
                        if let Some(nonce) = nonce_of(frame) {
                            let route = asker(&mut maps);
                            maps.nonces.insert((device_id.clone(), nonce), route);
                            Self::bound_answers(&mut maps, conn);
                        }
                    }
                    Some(Direct::ToUsageWaiters) => {
                        let waiting = maps.usage.get(device_id.as_str());
                        if !waiting.is_some_and(|w| w.iter().any(|a| a.conn == conn)) {
                            let route = asker(&mut maps);
                            maps.usage.entry(device_id.clone()).or_default().push(route);
                        }
                    }
                    None => {}
                }
            }
            // Route open-app answers by nonce to the requesting connection, as for
            // previews. Device routing would reach only the newest connection.
            TunToCp::OpenApp {
                device_id, frame, ..
            } => {
                if let Some(nonce) = nonce_of(frame) {
                    let route = asker(&mut maps);
                    maps.nonces.insert((device_id.clone(), nonce), route);
                    Self::bound_answers(&mut maps, conn);
                }
            }
            TunToCp::CloseApp { .. }
            | TunToCp::ConnectionGone { .. }
            | TunToCp::AppRelayFailed { .. }
            | TunToCp::Refused { .. } => {}
        }
    }

    fn stamp_refusal(maps: &mut Maps, device: String, nonce: String, asker: Asker) {
        let conn = asker.conn;
        let order = maps.refusal_order;
        maps.refusal_order += 1;
        maps.refusals.insert((device, nonce), (order, asker));
        let held = maps
            .refusals
            .values()
            .filter(|(_, a)| a.conn == conn)
            .count();
        if held > MAX_REFUSAL_ROUTES_PER_CONN {
            let oldest = maps
                .refusals
                .iter()
                .filter(|(_, (_, a))| a.conn == conn)
                .min_by_key(|(_, (order, _))| *order)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                maps.refusals.remove(&oldest);
            }
        }
    }

    /// Usage waiters are not counted: a connection waits at most once per
    /// device, so they are bounded already.
    fn bound_answers(maps: &mut Maps, conn: u64) {
        let held = maps.asks.values().filter(|a| a.asker.conn == conn).count()
            + maps.nonces.values().filter(|a| a.conn == conn).count();
        if held <= MAX_ANSWER_ROUTES_PER_CONN {
            return;
        }
        let oldest_ask = maps
            .asks
            .iter()
            .filter(|(_, a)| a.asker.conn == conn)
            .min_by_key(|(_, a)| a.asker.order)
            .map(|(ask, a)| (a.asker.order, *ask));
        let oldest_nonce = maps
            .nonces
            .iter()
            .filter(|(_, a)| a.conn == conn)
            .min_by_key(|(_, a)| a.order)
            .map(|(key, a)| (a.order, key.clone()));
        match (oldest_ask, oldest_nonce) {
            (Some((ask_order, ask)), Some((nonce_order, _))) if ask_order < nonce_order => {
                maps.asks.remove(&ask);
            }
            (_, Some((_, key))) => {
                maps.nonces.remove(&key);
            }
            (Some((_, ask)), None) => {
                maps.asks.remove(&ask);
            }
            (None, None) => {}
        }
    }

    /// The method neither delivers nor consumes an ask route when the reply
    /// names a different device. The control plane takes device identity from
    /// the requesting session, so a mismatch is not an answer to this route.
    /// Preserve the route for the correct reply.
    pub async fn take_ask(&self, device: &str, ask: u64) -> Option<(Asker, Option<u64>)> {
        let mut maps = self.maps.lock().await;
        match maps.asks.get(&ask) {
            Some(route) if route.device == device => {
                maps.asks.remove(&ask).map(|a| (a.asker, a.rid))
            }
            Some(_) => {
                tracing::warn!(
                    device_id = %device,
                    ask,
                    "answer named an ask for another device; dropped"
                );
                None
            }
            None => None,
        }
    }

    /// Retain only successfully written store reads for reconnect replay.
    pub async fn mark_written(&self, msg: &TunToCp) {
        let ask = match msg {
            TunToCp::TailRequest { ask, .. } | TunToCp::RangeRequest { ask, .. } => *ask,
            _ => return,
        };
        if let Some(route) = self.maps.lock().await.asks.get_mut(&ask) {
            route.written = true;
        }
    }

    /// Preserve arrival order without holding the routes lock across socket I/O.
    pub async fn written_unanswered(&self) -> Vec<TunToCp> {
        let maps = self.maps.lock().await;
        let mut requests: Vec<_> = maps.asks.values().filter(|r| r.written).collect();
        requests.sort_by_key(|r| r.asker.order);
        requests.into_iter().map(|r| r.request.clone()).collect()
    }

    pub async fn take_nonce(&self, device: &str, nonce: &str) -> Option<Asker> {
        self.maps
            .lock()
            .await
            .nonces
            .remove(&(device.to_string(), nonce.to_string()))
    }

    pub async fn take_usage(&self, device: &str) -> Vec<Asker> {
        self.maps
            .lock()
            .await
            .usage
            .remove(device)
            .unwrap_or_default()
    }

    /// Remove connection-specific routes at close, releasing their sender clones.
    /// A later reply with a nonzero ask id is dropped rather than routed to
    /// another connection. Replies with ask zero use device-level routing.
    /// Nonce replies also fall back to device-level routing when their route is gone.
    pub async fn forget_conn(&self, conn: u64) {
        let mut maps = self.maps.lock().await;
        maps.asks.retain(|_, a| a.asker.conn != conn);
        maps.nonces.retain(|_, a| a.conn != conn);
        maps.refusals.retain(|_, (_, a)| a.conn != conn);
        maps.usage.retain(|_, waiting| {
            waiting.retain(|a| a.conn != conn);
            !waiting.is_empty()
        });
    }

    /// Consume refusal routes separately from answer routes so a refusal lookup
    /// does not consume the route reserved for an ordinary answer.
    pub async fn take_refusal(&self, device: &str, nonce: &str) -> Option<Asker> {
        self.maps
            .lock()
            .await
            .refusals
            .remove(&(device.to_string(), nonce.to_string()))
            .map(|(_, asker)| asker)
    }

    /// The method counts refusal routes separately from
    /// [`AnswerRoutes::pending_for_conn`].
    #[doc(hidden)]
    pub async fn refusal_routes_for_conn(&self, conn: u64) -> usize {
        let maps = self.maps.lock().await;
        maps.refusals
            .values()
            .filter(|(_, a)| a.conn == conn)
            .count()
    }

    #[doc(hidden)]
    pub async fn pending_for_conn(&self, conn: u64) -> usize {
        let maps = self.maps.lock().await;
        maps.asks.values().filter(|a| a.asker.conn == conn).count()
            + maps.nonces.values().filter(|a| a.conn == conn).count()
            + maps
                .usage
                .values()
                .flatten()
                .filter(|a| a.conn == conn)
                .count()
    }
}

pub fn nonce_of(frame: &Frame) -> Option<String> {
    let body = frame.body.as_ref()?;
    if let Some(nonce) = body.get("nonce").and_then(serde_json::Value::as_str) {
        return Some(nonce.to_string());
    }
    let payload = body.get("payload").and_then(serde_json::Value::as_str)?;
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()?
        .get("nonce")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(body: serde_json::Value) -> Frame {
        Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: 0,
            kind: "read".into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        }
    }

    #[test]
    fn a_nonce_is_read_from_the_body_or_from_inside_the_signed_payload() {
        assert_eq!(
            nonce_of(&frame(serde_json::json!({ "nonce": "plain" }))).as_deref(),
            Some("plain")
        );
        let signed = serde_json::json!({
            "payload": serde_json::json!({ "action": "preview", "nonce": "signed" }).to_string(),
            "sig": "x",
        });
        assert_eq!(nonce_of(&frame(signed)).as_deref(), Some("signed"));
        assert_eq!(nonce_of(&frame(serde_json::json!({ "path": "a" }))), None);
    }

    fn forwarded(kind: proto::command::CommandKind, device: &str, nonce: &str) -> TunToCp {
        use proto::command::{Auth, Route};
        let spec = kind.spec();
        let body = match spec.auth {
            Auth::Signed { action, .. } => serde_json::json!({
                "payload": serde_json::json!({ "action": action, "nonce": nonce }).to_string(),
                "sig": "x",
            }),
            Auth::Session => serde_json::json!({ "nonce": nonce }),
        };
        let mut f = frame(body);
        f.kind = kind.as_wire().into();
        match spec.route {
            Route::AppOpen => TunToCp::OpenApp {
                device_id: device.into(),
                conn: 0,
                frame: f,
                tunel_origin: String::new(),
            },
            _ => TunToCp::Inbound {
                device_id: device.into(),
                frame: f,
            },
        }
    }

    #[tokio::test]
    async fn every_direct_by_nonce_kind_is_answered_to_the_connection_that_asked() {
        use proto::command::{CommandKind, Direct, Route};
        for kind in CommandKind::ALL {
            let spec = kind.spec();
            if !matches!(spec.route, Route::ControlPlane | Route::AppOpen) {
                continue;
            }
            let routes = AnswerRoutes::default();
            let (older, _older_rx) = mpsc::channel(1);
            let (newer, _newer_rx) = mpsc::channel(1);
            let mut asked = forwarded(kind, "dev", "n-asked");
            routes.stamp(&mut asked, 1, &older, None).await;
            let mut other = forwarded(kind, "dev", "n-other");
            routes.stamp(&mut other, 2, &newer, None).await;
            let route = routes.take_nonce("dev", "n-asked").await.map(|a| a.conn);
            let usage: Vec<u64> = routes
                .take_usage("dev")
                .await
                .into_iter()
                .map(|a| a.conn)
                .collect();
            match spec.direct {
                Some(Direct::ByNonce) => {
                    assert_eq!(route, Some(1), "{kind:?}'s answer lost its asker");
                    assert!(usage.is_empty(), "{kind:?} waited for a usage answer");
                }
                Some(Direct::ToUsageWaiters) => {
                    assert_eq!(route, None, "{kind:?} left a nonce route");
                    assert_eq!(usage, vec![1, 2], "{kind:?}'s waiters");
                }
                None => {
                    assert_eq!(route, None, "{kind:?} left a nonce route");
                    assert!(usage.is_empty(), "{kind:?} waited for a usage answer");
                }
            }
        }
    }
}

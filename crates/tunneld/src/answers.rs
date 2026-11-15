//! Which open connection an answer from the control plane belongs to.
//!
//! A device can hold more than one connection at once — the installed app and
//! a Safari tab on the same phone — and [`crate::App::direct`] is keyed by
//! device, so it reaches only the newest. An answer to a question the older
//! one asked went there, and a page that never asked it discarded it. This
//! records, per question, the connection that asked, so the answer returns to
//! that connection; an answer that carries no correlation still takes the
//! device route, which is what either side writes when it is older than this.
//!
//! Three keys, one per shape of question:
//!
//! - a tail or a range request carries an `ask` id this daemon mints and the
//!   control plane echoes;
//! - a `read`, `resolve_paths`, `found_transcript`, `finished_children`,
//!   `preview` or `launch_models` carries the device's own nonce, which its
//!   answer echoes;
//! - a usage check carries none that its answer echoes, because the control
//!   plane runs one check at a time and answers every device that asked while
//!   it ran with one message — so its route is the set of connections waiting.
//!
//! Nothing here is durable. A route lives as long as the connection that asked
//! or until its answer arrives, whichever is first.
//!
//! Apart from those three, every command that carries a nonce also leaves a
//! **refusal route**, read only by a `request_refused`: the control plane's
//! word that it could not carry the command out. A `stop` or a `compact` is
//! acknowledged by publishing, so it has no answer route, and without one its
//! refusal would take the device route to the newest connection — a page that
//! never sent it, which discards it while the page that did waits out its
//! deadline. A refusal route is never taken for a command that succeeds, so
//! each connection keeps at most [`MAX_REFUSAL_ROUTES_PER_CONN`] and drops its
//! oldest first; a dropped one only sends a refusal the device route's way,
//! as every refusal went before.

use proto::command::{CommandKind, Direct};
use proto::frame::Frame;
use proto::link::TunToCp;
use proto::wire::ServerMsg;
use rand::{rngs::OsRng, RngCore};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, Mutex};

/// The most refusal routes one connection holds. A phone has a handful of
/// commands in flight at once, so the oldest of more than this is a command
/// that was answered some other way long ago.
pub const MAX_REFUSAL_ROUTES_PER_CONN: usize = 64;

/// The connection that asked, and when.
#[derive(Clone)]
pub struct Asker {
    pub conn: u64,
    pub tx: mpsc::Sender<ServerMsg>,
    pub asked_at: std::time::Instant,
}

#[derive(Default)]
struct Maps {
    /// By ask id, with the device the request came from.
    asks: HashMap<u64, (String, Asker)>,
    /// By `(device, nonce)`.
    nonces: HashMap<(String, String), Asker>,
    /// By device: every connection waiting for a usage answer, at most once
    /// each.
    usage: HashMap<String, Vec<Asker>>,
    /// By `(device, nonce)`, for a `request_refused` alone, each with its
    /// order of arrival. The order is what eviction reads: it sorts as
    /// `asked_at` does, and two routes stamped within one clock tick still
    /// tell apart which came first.
    refusals: HashMap<(String, String), (u64, Asker)>,
    /// The next arrival order handed out above.
    refusal_order: u64,
}

#[derive(Default)]
pub struct AnswerRoutes {
    maps: Mutex<Maps>,
    /// Counts connection ids, which never leave this process. Ask ids are not
    /// drawn from it: see [`AnswerRoutes::fresh_ask`].
    conns: AtomicU64,
}

impl AnswerRoutes {
    /// A new connection's id. The first is `1`.
    pub fn next_id(&self) -> u64 {
        self.conns.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// An ask id: random, nonzero, and not held by any live route.
    ///
    /// Random rather than counted because an ask id leaves this process and
    /// can come back after it has restarted. The control plane holds its
    /// outbox while the link is down and drains it into the next one, so an
    /// answer to a question the previous daemon routed can arrive at a daemon
    /// whose counter has started again — and a counter starting at one would
    /// hand that stale answer the route of a fresh request with the same
    /// number, on whatever device made it.
    fn fresh_ask(live: &HashMap<u64, (String, Asker)>) -> u64 {
        loop {
            let ask = OsRng.next_u64();
            if ask != 0 && !live.contains_key(&ask) {
                return ask;
            }
        }
    }

    /// Records the connection asking `msg`, before it is sent to the control
    /// plane, so the answer cannot arrive ahead of its route. A tail or range
    /// request is given its ask id here.
    pub async fn stamp(&self, msg: &mut TunToCp, conn: u64, tx: &mpsc::Sender<ServerMsg>) {
        let asker = || Asker {
            conn,
            tx: tx.clone(),
            asked_at: std::time::Instant::now(),
        };
        let mut maps = self.maps.lock().await;
        if let TunToCp::Inbound { device_id, frame }
        | TunToCp::OpenApp {
            device_id, frame, ..
        } = &*msg
        {
            if let Some(nonce) = nonce_of(frame) {
                Self::stamp_refusal(&mut maps, device_id.clone(), nonce, asker());
            }
        }
        match msg {
            TunToCp::TailRequest { device_id, ask, .. }
            | TunToCp::RangeRequest { device_id, ask, .. } => {
                let fresh = Self::fresh_ask(&maps.asks);
                *ask = fresh;
                maps.asks.insert(fresh, (device_id.clone(), asker()));
            }
            // How the answer finds its asker is the command table's to say, so
            // a kind given a direct answer there is routed here without a
            // second list to remember.
            TunToCp::Inbound { device_id, frame } => {
                match CommandKind::from_wire(&frame.kind).and_then(|kind| kind.spec().direct) {
                    Some(Direct::ByNonce) => {
                        if let Some(nonce) = nonce_of(frame) {
                            maps.nonces.insert((device_id.clone(), nonce), asker());
                        }
                    }
                    Some(Direct::ToUsageWaiters) => {
                        let waiting = maps.usage.entry(device_id.clone()).or_default();
                        if !waiting.iter().any(|a| a.conn == conn) {
                            waiting.push(asker());
                        }
                    }
                    None => {}
                }
            }
            // The answer to an open carries the opener's nonce and is routed
            // by it, as a preview's is, so it reaches the connection that
            // asked and not the device's newest.
            TunToCp::OpenApp {
                device_id, frame, ..
            } => {
                if let Some(nonce) = nonce_of(frame) {
                    maps.nonces.insert((device_id.clone(), nonce), asker());
                }
            }
            TunToCp::CloseApp { .. }
            | TunToCp::ConnectionGone { .. }
            | TunToCp::AppRelayFailed { .. }
            | TunToCp::Refused { .. } => {}
        }
    }

    /// Records a refusal route, dropping this connection's oldest past
    /// [`MAX_REFUSAL_ROUTES_PER_CONN`].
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

    /// Takes the route for `ask` if it was asked by `device`.
    ///
    /// An answer naming another device's ask is dropped and the route left
    /// where it is, so that the asker can still be answered: the control plane
    /// takes the device from the session that asked, so a mismatch is an
    /// answer this daemon did not route, and it must neither deliver nor
    /// consume.
    pub async fn take_ask(&self, device: &str, ask: u64) -> Option<Asker> {
        let mut maps = self.maps.lock().await;
        match maps.asks.get(&ask) {
            Some((asked_by, _)) if asked_by == device => maps.asks.remove(&ask).map(|(_, a)| a),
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

    /// Drops every route this connection holds. Called when it closes: an
    /// answer for it afterwards reaches no one rather than another connection.
    pub async fn forget_conn(&self, conn: u64) {
        let mut maps = self.maps.lock().await;
        maps.asks.retain(|_, (_, a)| a.conn != conn);
        maps.nonces.retain(|_, a| a.conn != conn);
        maps.refusals.retain(|_, (_, a)| a.conn != conn);
        maps.usage.retain(|_, waiting| {
            waiting.retain(|a| a.conn != conn);
            !waiting.is_empty()
        });
    }

    /// Takes the refusal route for `(device, nonce)`: the connection that sent
    /// the command a `request_refused` names. Leaves every answer route alone,
    /// so a refusal never uses up the route an ordinary answer would take.
    pub async fn take_refusal(&self, device: &str, nonce: &str) -> Option<Asker> {
        self.maps
            .lock()
            .await
            .refusals
            .remove(&(device.to_string(), nonce.to_string()))
            .map(|(_, asker)| asker)
    }

    /// How many refusal routes this connection holds. Counted apart from
    /// [`AnswerRoutes::pending_for_conn`], which is about answers.
    #[doc(hidden)]
    pub async fn refusal_routes_for_conn(&self, conn: u64) -> usize {
        let maps = self.maps.lock().await;
        maps.refusals
            .values()
            .filter(|(_, a)| a.conn == conn)
            .count()
    }

    /// How many answer routes this connection holds, across the three answer
    /// maps. Refusal routes are not answers and are not counted here.
    #[doc(hidden)]
    pub async fn pending_for_conn(&self, conn: u64) -> usize {
        let maps = self.maps.lock().await;
        maps.asks.values().filter(|(_, a)| a.conn == conn).count()
            + maps.nonces.values().filter(|a| a.conn == conn).count()
            + maps
                .usage
                .values()
                .flatten()
                .filter(|a| a.conn == conn)
                .count()
    }
}

/// The correlation token a frame carries: `body.nonce`, or else the `nonce`
/// inside the signed envelope's `body.payload`, which is a JSON string.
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

    /// The message a command of `kind` reaches the control plane as, carrying
    /// `nonce` where that command carries one.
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

    /// Every kind the table answers by nonce has its answer routed to the
    /// connection that asked, even when a newer connection of the same device
    /// asked something too, and no other kind leaves an answer route by nonce.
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
            routes.stamp(&mut asked, 1, &older).await;
            let mut other = forwarded(kind, "dev", "n-other");
            routes.stamp(&mut other, 2, &newer).await;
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

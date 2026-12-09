//! Answers a `launch_models` request with the models one harness row of the
//! launch picker offers. The answer goes to the requesting device alone and
//! is never stored.
//!
//! **Nothing here runs on the link reader.** The reader serves the heartbeat
//! and the Stop, and every row's answer can wait on something outside this
//! process: Ollama on a socket, or a Claude or Codex process that this daemon
//! starts.
//! The reader only chooses where the request is answered:
//!
//! * The Ollama row is answered on a worker slot, as a `read` is. With no slot
//!   free the request gets no answer and the phone's own deadline expires,
//!   because no answer shape means "busy", and answering "unreachable" would
//!   make a false claim about the source.
//! * The Claude Code and Codex rows are each answered by at most one dedicated
//!   thread per row, never a worker slot, for the same reason as the
//!   weekly-limits check (`commands::ask_usage`): each starts a harness and
//!   can wait out the whole deadline, and a slot held that long is unavailable
//!   to a Stop. A request that arrives while its row's thread runs is added to
//!   that row's waiters and answered from the same reading, under its own
//!   nonce.

use std::sync::Arc;

use proto::harness::{Harness, Provider};
use proto::link::CpToTun;
use proto::payload::{self, LaunchModelsAnswer};

use super::{frame, Cp, MAX_INBOUND_WORKERS};
use crate::launch_models::LaunchRow;

/// Returns the row a harness and a provider word name, or `None` when no
/// launch can start that row: a provider word this build does not recognise,
/// or Ollama under a harness other than Codex. This is the only parser of that
/// pair. A `launch_models` request, a launch's own check (`launch_provider`)
/// and the recents a launch records all call it.
pub(crate) fn row_for(harness: Harness, provider: Option<&str>) -> Option<LaunchRow> {
    let provider = match provider {
        None => None,
        Some(word) => match (Provider::from_word(word), harness) {
            (Some(p @ Provider::Ollama), Harness::Codex) => Some(p),
            _ => return None,
        },
    };
    Some(LaunchRow { harness, provider })
}

/// Sends `device_id` the answer to its request for `row`, computed off the
/// link reader.
///
/// When `row` is `None` (no launch could start it), the request is answered at
/// once as unreachable. That costs nothing and leaves no model wheel waiting
/// for its deadline.
pub(crate) fn ask(cp: &Arc<Cp>, device_id: String, row: Option<LaunchRow>, nonce: String) {
    let Some(row) = row else {
        tracing::warn!("a launch_models named a row no launch can start; answered as unreachable");
        send(cp, device_id, unreachable(nonce));
        return;
    };
    if starts_a_harness(row) {
        ask_coalesced(cp, row, device_id, nonce);
        return;
    }
    let Some(slot) = cp.take_worker_slot() else {
        tracing::warn!(
            in_flight = MAX_INBOUND_WORKERS,
            row = %row.key(),
            "too many inbound frames are already being handled; a launch_models was not answered"
        );
        return;
    };
    let me = cp.clone();
    std::thread::spawn(move || {
        let _slot = slot;
        let answer = me
            .usage
            .launch_models()
            .answer(row, &nonce, || me.usage_now());
        send(&me, device_id, answer);
    });
}

/// Whether answering `row` starts a harness: a row on the harness's own
/// backend. Ollama is asked over HTTP instead.
fn starts_a_harness(row: LaunchRow) -> bool {
    row.provider.is_none()
}

/// Adds a device to the waiters for `row`'s offer, and starts that row's
/// answering thread if none is running.
fn ask_coalesced(cp: &Arc<Cp>, row: LaunchRow, device_id: String, nonce: String) {
    let start = {
        let mut all = cp.usage.launch_models_waiters();
        let waiters = all.entry(row.key()).or_default();
        waiters.asks.push((device_id, nonce));
        !std::mem::replace(&mut waiters.running, true)
    };
    if start {
        let me = cp.clone();
        std::thread::spawn(move || answer_coalesced(&me, row));
    }
}

/// Answers every waiter for `row`'s offer, until its waiter list is empty.
///
/// Each pass reads the offer first and only then takes the waiters, so every
/// request that arrived while the harness was being asked is answered from
/// that one reading, each under its own nonce. The thread ends after a pass
/// when no request arrived while it was sending, so it never reads the offer
/// with no waiter.
fn answer_coalesced(cp: &Cp, row: LaunchRow) {
    // Without this guard, a panic below would leave `running` set, and every
    // later request would be added to the waiters of a thread that no longer
    // exists. The requests already waiting stay listed, so the thread that
    // the next request starts answers them.
    let _release = super::usage_state::OnPanic(|| {
        let mut all = cp.usage.launch_models_waiters();
        all.entry(row.key()).or_default().running = false;
    });
    loop {
        // The empty nonce is replaced with each requester's own below.
        let read = cp.usage.launch_models().answer(row, "", || cp.usage_now());
        let asks = std::mem::take(
            &mut cp
                .usage
                .launch_models_waiters()
                .entry(row.key())
                .or_default()
                .asks,
        );
        for (device_id, nonce) in asks {
            send(
                cp,
                device_id,
                LaunchModelsAnswer {
                    nonce,
                    ..read.clone()
                },
            );
        }
        let mut all = cp.usage.launch_models_waiters();
        let waiters = all.entry(row.key()).or_default();
        if waiters.asks.is_empty() {
            waiters.running = false;
            return;
        }
    }
}

fn unreachable(nonce: String) -> LaunchModelsAnswer {
    LaunchModelsAnswer {
        nonce,
        models: Vec::new(),
        recent: Vec::new(),
        default: None,
        unreachable: true,
    }
}

/// Queues one device's answer as a [`CpToTun::Direct`]. It is never stored and
/// never published, so it carries no sequence and reaches no other device.
fn send(cp: &Cp, device_id: String, answer: LaunchModelsAnswer) {
    let body = match serde_json::to_value(&answer) {
        Ok(body) => body,
        Err(err) => {
            tracing::warn!(error = %err, "a launch_models answer could not be encoded");
            return;
        }
    };
    cp.queue(CpToTun::Direct {
        device_id,
        frame: frame("control", None, payload::LAUNCH_MODELS_ANSWER, body),
    });
}

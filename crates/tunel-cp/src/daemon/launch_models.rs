//! Answers a `launch_models` request with the models one harness row of the
//! launch picker offers. The answer goes to the requesting device alone and
//! is never stored.
//!
//! **Nothing here runs on the link reader.** The reader serves the heartbeat
//! and the Stop, and every row's answer can wait on something outside this
//! process: Ollama on a socket, or a Codex process that this daemon starts.
//! The reader only chooses where the request is answered:
//!
//! * Claude Code and Ollama rows are answered on a worker slot, as a `read`
//!   is. With no slot free the request gets no answer and the phone's own
//!   deadline expires, because no answer shape means "busy", and answering
//!   "unreachable" would make a false claim about the harness.
//! * The Codex row is answered by at most one dedicated thread, never a worker
//!   slot, for the same reason as the weekly-limits check
//!   (`commands::ask_usage`): it starts a harness and can wait out the whole
//!   deadline, and a slot held that long is unavailable to a Stop. A request
//!   that arrives while that thread runs is added to its waiters and answered
//!   from the same reading, under its own nonce.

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
    if row.harness == Harness::Codex && row.provider.is_none() {
        ask_codex(cp, device_id, nonce);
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

const CODEX: LaunchRow = LaunchRow {
    harness: Harness::Codex,
    provider: None,
};

/// Adds a device to the waiters for Codex's offer, and starts the answering
/// thread if none is running.
fn ask_codex(cp: &Arc<Cp>, device_id: String, nonce: String) {
    let start = {
        let mut waiters = cp.usage.launch_models_waiters();
        waiters.asks.push((device_id, nonce));
        !std::mem::replace(&mut waiters.running, true)
    };
    if start {
        let me = cp.clone();
        std::thread::spawn(move || answer_codex(&me));
    }
}

/// Answers every waiter for Codex's offer, until the waiter list is empty.
///
/// Each pass reads the offer first and only then takes the waiters, so every
/// request that arrived while Codex was being queried is answered from that
/// one reading, each under its own nonce. The thread ends after a pass when no
/// request arrived while it was sending, so it never reads the offer with no
/// waiter.
fn answer_codex(cp: &Cp) {
    // Without this guard, a panic below would leave `running` set, and every
    // later request would be added to the waiters of a thread that no longer
    // exists. The requests already waiting stay listed, so the thread that
    // the next request starts answers them.
    struct Release<'a>(&'a Cp);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0.usage.launch_models_waiters().running = false;
            }
        }
    }
    let _release = Release(cp);
    loop {
        // The empty nonce is replaced with each requester's own below.
        let read = cp
            .usage
            .launch_models()
            .answer(CODEX, "", || cp.usage_now());
        let asks = std::mem::take(&mut cp.usage.launch_models_waiters().asks);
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
        let mut waiters = cp.usage.launch_models_waiters();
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

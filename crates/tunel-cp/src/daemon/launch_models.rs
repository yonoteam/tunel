//! Answers a `launch_models`: which models one harness row of the launch
//! picker offers, sent to the asking device alone and never stored.
//!
//! **Nothing here runs on the link reader.** The reader is what services the
//! heartbeat and the Stop, and every row's answer can wait on something
//! outside this process: Ollama on a socket, Codex on a process this side
//! starts. So the reader only decides where the ask goes:
//!
//! * Claude Code and Ollama are answered on a worker slot, as a `read` is.
//!   With no slot free the ask is not answered and the phone's own
//!   deadline speaks, because no answer shape says "busy" and "unreachable"
//!   would say something untrue about the harness.
//! * Codex is answered by at most one thread of its own, never a worker slot,
//!   for the reason the weekly-limits check is (`commands::ask_usage`): it
//!   starts a harness and can wait out its whole deadline, and a slot held that
//!   long is one a Stop cannot have. An ask arriving while it runs joins its
//!   waiters and is answered from the same reading, under its own nonce.

use std::sync::Arc;

use proto::harness::{Harness, Provider};
use proto::link::CpToTun;
use proto::payload::{self, LaunchModelsAnswer};

use super::{frame, Cp, MAX_INBOUND_WORKERS};
use crate::launch_models::LaunchRow;

/// The row a harness and a provider word name, or `None` for one no launch
/// can start: a provider word this build does not know, or Ollama under a
/// harness other than Codex. The one reading of that pair: a `launch_models`
/// ask, a launch's own check (`launch_provider`) and the recents a launch
/// records all come here.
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

/// Sends `device_id` the answer to its ask for `row`, off the reader.
///
/// `row` is `None` for a row no launch could start; that one is answered at
/// once as unreachable, which costs nothing and leaves no wheel waiting.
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
        let answer = me.launch_models().answer(row, &nonce, || me.usage_now());
        send(&me, device_id, answer);
    });
}

const CODEX: LaunchRow = LaunchRow {
    harness: Harness::Codex,
    provider: None,
};

/// Queues a device for Codex's offer, and starts the one thread that answers
/// it if none is running.
fn ask_codex(cp: &Arc<Cp>, device_id: String, nonce: String) {
    let start = {
        let mut waiters = cp
            .launch_models_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        waiters.asks.push((device_id, nonce));
        !std::mem::replace(&mut waiters.running, true)
    };
    if start {
        let me = cp.clone();
        std::thread::spawn(move || answer_codex(&me));
    }
}

/// Answers everyone waiting on Codex's offer, until nobody is.
///
/// Each pass reads the offer first and only then takes the waiters, so every
/// ask that arrived while Codex was being asked is answered from that one
/// reading, each under its own nonce. A pass ends the thread when nobody asked
/// while it was answering, so no reading is taken for nobody.
fn answer_codex(cp: &Cp) {
    // A panic below would otherwise leave the thread marked as running, and
    // every later ask would join one that never answers. The asks already
    // waiting stay listed, so the next ask's thread answers them.
    struct Release<'a>(&'a Cp);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0
                    .launch_models_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .running = false;
            }
        }
    }
    let _release = Release(cp);
    loop {
        // The nonce is each asker's own, written in below.
        let read = cp.launch_models().answer(CODEX, "", || cp.usage_now());
        let asks = std::mem::take(
            &mut cp
                .launch_models_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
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
        let mut waiters = cp
            .launch_models_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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

/// One device's answer, as a [`CpToTun::Direct`]: never stored and never
/// published, so it carries no sequence and reaches no other phone.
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

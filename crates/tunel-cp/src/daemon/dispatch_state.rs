//! Command dispatch state kept between signed commands: the stops in flight
//! and the log of spent nonces.

use super::StopMode;
use std::collections::HashMap;
use std::sync::Mutex;

pub(crate) struct Dispatch {
    /// Nonces of stop commands that joined a stop already running, keyed by
    /// model id and requested mode.
    stop_waiters: Mutex<HashMap<(String, StopMode), Vec<String>>>,
    /// Nonces of signed commands already executed here, so that no command
    /// executes twice.
    ///
    /// **This is the second of two nonce logs and neither is optional**, as
    /// the strict parse also runs in both daemons. `tunneld` checks every
    /// signed kind at the trust boundary, but the link that carries a frame
    /// here is a loopback socket with no authentication of its own. Without
    /// this log, one misconfigured listener would leave the control plane with
    /// no freshness check at all.
    ///
    /// The log lives under `store_dir`, beside the trace: this process must
    /// already be able to write that directory, and a reprovision removes the
    /// log together with the trace.
    nonces: proto::freshness::NonceLog,
}

impl Dispatch {
    pub(super) fn new(nonces: proto::freshness::NonceLog) -> Self {
        Self {
            stop_waiters: Mutex::new(HashMap::new()),
            nonces,
        }
    }

    pub(super) fn nonces(&self) -> &proto::freshness::NonceLog {
        &self.nonces
    }

    /// Joins identical model and mode stops before they occupy workers. The
    /// first caller gets `false` and runs the blocking stop. Every later caller
    /// gets `true`, and its nonce is recorded to receive the first stop's
    /// outcome.
    pub(super) fn join_stop_in_flight(&self, model_id: &str, mode: StopMode, nonce: &str) -> bool {
        let mut waiters = self.stop_waiters.lock().expect("stop waiters");
        match waiters.get_mut(&(model_id.to_string(), mode)) {
            Some(nonces) => {
                nonces.push(nonce.to_string());
                true
            }
            None => {
                waiters.insert((model_id.to_string(), mode), Vec::new());
                false
            }
        }
    }

    /// Clears the in-flight mark and returns the nonces that joined it. Also
    /// releases the mark of a stop that never ran.
    pub(super) fn finish_stop_in_flight(&self, model_id: &str, mode: StopMode) -> Vec<String> {
        self.stop_waiters
            .lock()
            .expect("stop waiters")
            .remove(&(model_id.to_string(), mode))
            .unwrap_or_default()
    }
}

//! The connection to `tunneld`, kept apart from the rest of `Cp`.
//!
//! `Outbox` (`outbox.rs`) owns the *queue*; `Link` owns the *connection* —
//! the closure flag a stalled write sets, the loop that drains the outbox
//! onto a writer, and the redial loop that keeps dialling `tunneld` until
//! shutdown. They cooperate rather than overlap: `drain_to` calls
//! `outbox.take_batch`/is answered by it, and `close` calls `outbox.wake()`
//! so a drainer parked on the condvar notices the connection is gone instead
//! of waiting out its full park.
//!
//! `dial_loop` and `serve` are free functions taking `&Arc<Cp>` rather than
//! methods on `Link`, because serving a connection dispatches inbound
//! messages into the command layer (`Cp::on_tunnel_message`), which needs the
//! whole daemon — not just the link. `run()`, the daemon's entry point,
//! deliberately stays on `Cp` in `mod.rs`: a reader looking for the start of
//! the program should find it there, not inside the module that owns one
//! connection.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use proto::link::TunToCp;

use super::outbox::Outbox;
use super::Cp;

/// First delay before redialling the tunnel, doubled up to `RECONNECT_MAX`.
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(4);

/// The tunnel connection's own closure flag and the loops built on it.
pub(crate) struct Link {
    /// Stops the current drainer without stopping the daemon's redial loop.
    /// Reset directly by `dial_loop` on a fresh connect — same module, so the
    /// field needs no setter beyond the `close` this type publishes.
    closed: AtomicBool,
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub(crate) fn close(&self, outbox: &Outbox) {
        self.closed.store(true, Ordering::Relaxed);
        outbox.wake();
    }

    /// Drains once without retry. Persisted deliveries recover through
    /// history; direct notifications are not stored and are lost on write
    /// failure.
    pub(crate) fn drain_to(
        &self,
        outbox: &Outbox,
        mut writer: UnixStream,
        stopping: impl Fn() -> bool,
    ) {
        loop {
            let Some(batch) = outbox.take_batch(|| self.is_closed() || stopping()) else {
                return;
            };
            for msg in batch {
                let Ok(line) = serde_json::to_string(&msg) else {
                    continue;
                };
                if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                    self.close(outbox);
                    return;
                }
            }
        }
    }
}

/// Runs the tunnel dial loop on the calling thread, for a test standing in
/// for `tunneld`. Serves the link and nothing else — no heartbeat thread —
/// so a caller must drive that itself if the test needs one.
#[cfg(feature = "testing")]
pub(crate) fn run_link(cp: &Arc<Cp>) {
    dial_loop(cp);
}

/// Redials until shutdown so tunnel restart cannot permanently sever the
/// heartbeat and stop control path.
pub(crate) fn dial_loop(cp: &Arc<Cp>) {
    let mut backoff = RECONNECT_MIN;
    while !cp.stopping() {
        match UnixStream::connect(&cp.cfg.tunnel_socket) {
            Ok(stream) => {
                backoff = RECONNECT_MIN;
                cp.link.closed.store(false, Ordering::Relaxed);
                // A new link may be a new tunnel, holding none of what this
                // control plane published to the last one.
                cp.forget_published_models();
                if let Err(err) = serve(cp, stream) {
                    tracing::warn!(error = %err, "the tunnel link ended");
                }
                tracing::info!("the tunnel link closed; redialling");
                // Back off an accept-and-immediate-hangup loop.
                cp.park(RECONNECT_MIN);
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not reach the tunnel; retrying");
                cp.park(backoff);
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
}

/// One connection to the tunnel, served until it closes.
pub(crate) fn serve(cp: &Arc<Cp>, stream: UnixStream) -> anyhow::Result<()> {
    let writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    let drainer = cp.clone();
    let drain = std::thread::spawn(move || {
        drainer
            .link
            .drain_to(&drainer.outbox, writer, || drainer.stopping())
    });

    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<TunToCp>(&line) else {
            tracing::warn!("unparseable line from the tunnel: {line:?}");
            continue;
        };
        // A malformed message must not take down heartbeat and stop control.
        if let Err(err) = cp.on_tunnel_message(msg) {
            tracing::warn!(error = %err, "failed to handle a message from the tunnel");
        }
    }

    cp.link.close(&cp.outbox);
    // Every phone's connection went with the link, and `tunneld` sends no
    // `ConnectionGone` for them.
    cp.apps.link_lost();
    let _ = drain.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::{mpsc, Arc, Barrier};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Link, Outbox};

    /// Overall deadline for the drainer to unblock, well inside the
    /// `DRAIN_PARK` poll (`outbox.rs`, private, 250ms) that would otherwise
    /// eventually catch it regardless. `Outbox::take_batch` discards
    /// `wait_timeout`'s `WaitTimeoutResult` (keeps only the guard), so
    /// nothing outside `Outbox` can distinguish "woken by notify" from
    /// "woken because the park elapsed" except by timing it — there is no
    /// formulation of this test with no timing margin at all, given what
    /// `Outbox`'s public surface exposes.
    ///
    /// 100ms is chosen for the widest defensible gap in both directions: a
    /// real notify wakes an uncontended condvar in well under a millisecond
    /// even on a loaded machine, leaving roughly two orders of magnitude of
    /// headroom on the "should pass" side; and it leaves 150ms (60%) of
    /// headroom below the ~250ms the mutated path (`close` without
    /// `outbox.wake()`) actually takes, so a failure here is a timeout, not
    /// a near miss.
    const PROMPT_BUDGET: Duration = Duration::from_millis(100);

    /// How often `close()` is retried while waiting for the drainer.
    /// `Condvar::notify_all` only wakes a thread already parked in
    /// `wait_timeout`; one fired too early, before the drainer has finished
    /// registering as a waiter, is simply lost, with nothing to retry it —
    /// which is exactly what happened to a single `close()` call fired after
    /// one fixed sleep in an earlier version of this test (see history).
    /// Re-issuing `close()` on this cadence turns "the sleep must exceed the
    /// unmeasurable barrier-to-park gap" into "the gap must exceed one
    /// retry interval", which shrinks the flake window from one guessed
    /// number to the much smaller one of "did *any* of ~100 attempts land
    /// while parked" — and costs nothing extra when it lands on the first
    /// try, which is the overwhelming common case.
    const RENOTIFY_INTERVAL: Duration = Duration::from_millis(1);

    /// `Link::close`'s call to `outbox.wake()` exists to unblock a drainer
    /// immediately rather than making it wait out `DRAIN_PARK` — see the
    /// doc comment on `close`. Nothing in the integration suite can tell the
    /// two apart, because every timeout in it is generous next to 250ms
    /// (`CollectedLink`'s `QUIET_TIMEOUT` in `testing.rs` is 5s); this pins
    /// the promptness directly, the way `registry_gate.rs`'s own inline
    /// tests pin its nonblocking promise.
    ///
    /// A `Barrier` proves the drainer's `stop` closure — which `take_batch`
    /// evaluates just before it parks on the condvar — has run once,
    /// ruling out the much larger and more variable delay of thread spawn
    /// and first scheduling. It does **not** prove the drainer has gone on
    /// to actually register as a condvar waiter: `Outbox` holds no "now
    /// parked" signal a caller outside it can observe, so the handful of
    /// instructions between the closure returning and `wait_timeout`
    /// actually parking is a gap this test cannot see into. Rather than bet
    /// a single `close()` call on a fixed sleep spanning that gap — which is
    /// exactly the shape of window an earlier version of this test lost to
    /// a lost wakeup on a loaded machine — `close()` is retried every
    /// `RENOTIFY_INTERVAL` until the drainer answers or `PROMPT_BUDGET`
    /// runs out, so only one retry needs to land after the drainer parks,
    /// not the first call.
    #[test]
    fn a_closed_link_wakes_a_parked_drainer_before_the_next_poll() {
        let outbox = Arc::new(Outbox::new());
        let link = Arc::new(Link::new());
        let barrier = Arc::new(Barrier::new(2));
        let synced = Arc::new(AtomicBool::new(false));

        let (tx, rx) = mpsc::channel();
        let drainer_outbox = outbox.clone();
        let drainer_link = link.clone();
        let drainer_barrier = barrier.clone();
        let drainer_synced = synced.clone();
        thread::spawn(move || {
            let batch = drainer_outbox.take_batch(|| {
                // Only the first call synchronises; later calls (a spurious
                // wake, or the park elapsing) must not block on a barrier
                // the main thread has already stopped waiting on.
                if !drainer_synced.swap(true, Ordering::SeqCst) {
                    drainer_barrier.wait();
                }
                drainer_link.is_closed()
            });
            // `Ok(None)` here means the batch was stop()'d, not delivered —
            // exactly what an empty, never-published outbox should do.
            let _ = tx.send(batch.is_none());
        });

        // Blocks until the drainer's stop closure has run once: it is about
        // to call `wait_timeout`, though not yet provably parked in it — see
        // the doc comment above on why that residual gap still matters.
        barrier.wait();

        let deadline = Instant::now() + PROMPT_BUDGET;
        let outcome = loop {
            link.close(&outbox);
            match rx.recv_timeout(RENOTIFY_INTERVAL) {
                Ok(no_batch) => break Some(no_batch),
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                Err(RecvTimeoutError::Timeout) => break None,
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };

        match outcome {
            Some(true) => {}
            Some(false) => panic!("take_batch returned a batch; nothing was ever queued"),
            None => panic!(
                "the drainer did not unblock within {PROMPT_BUDGET:?} even though close() was \
                 retried every {RENOTIFY_INTERVAL:?}; either close() is not waking a parked \
                 drainer, or the drainer never reached take_batch's park at all"
            ),
        }
    }
}

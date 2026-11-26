//! The connection to `tunneld`, kept apart from the rest of `Cp`.
//!
//! `Outbox` (`outbox.rs`) owns the *queue*. `Link` owns the *connection*:
//! the closure flag a failed write sets, the loop that drains the outbox onto
//! a writer, and the loop that redials `tunneld` until shutdown. `drain_to`
//! takes batches with `outbox.take_batch`, and `close` calls `outbox.wake()`
//! so a drainer parked on the outbox's condvar returns as soon as the
//! connection closes instead of waiting out its full park.
//!
//! `dial_loop` and `serve` are free functions taking `&Arc<Cp>` rather than
//! methods on `Link`, because serving a connection dispatches inbound
//! messages into the command layer (`Cp::on_tunnel_message`), which needs the
//! whole daemon, not only the link. `run()`, the daemon's entry point,
//! deliberately stays on `Cp` in `mod.rs`, so a reader looking for the start
//! of the program finds it there rather than in the module that owns one
//! connection.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use proto::link::TunToCp;

use super::commands;
use super::outbox::Outbox;
use super::Cp;

/// The first delay before redialling the tunnel after a failed connect. Each
/// further failure doubles it, up to `RECONNECT_MAX`.
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(4);

/// The tunnel connection's closure flag and the loops that use it.
pub(crate) struct Link {
    /// Stops the current drainer without stopping the daemon's redial loop.
    /// `dial_loop`, in this module, clears it directly on each new connection,
    /// so the type needs no setter besides `close`.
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

    /// Writes queued messages to `writer` until the link closes or the daemon
    /// stops, without retrying a failed write. A failed write closes the link.
    /// Persisted frames are recovered from history after reconnecting. Direct
    /// messages are not stored, so a failed write loses them.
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

/// Runs the tunnel dial loop on the calling thread, for a test that stands in
/// for `tunneld`. It serves the link and starts no heartbeat thread, so a test
/// that needs heartbeats must drive them itself.
#[cfg(feature = "testing")]
pub(crate) fn run_link(cp: &Arc<Cp>) {
    dial_loop(cp);
}

/// Redials until shutdown, so a `tunneld` restart cannot permanently cut the
/// path that carries the heartbeat and the stop control.
pub(crate) fn dial_loop(cp: &Arc<Cp>) {
    let mut backoff = RECONNECT_MIN;
    while !cp.shutdown.stopping() {
        match UnixStream::connect(&cp.cfg.tunnel_socket) {
            Ok(stream) => {
                backoff = RECONNECT_MIN;
                cp.link.closed.store(false, Ordering::Relaxed);
                // A new link may be a new `tunneld` process, which holds none
                // of the activity map this daemon published to the last one,
                // so the next map is sent in full.
                cp.forget_published_models();
                if let Err(err) = serve(cp, stream) {
                    tracing::warn!(error = %err, "the tunnel link ended");
                }
                tracing::info!("the tunnel link closed; redialling");
                // Delays the redial so a peer that accepts and hangs up at
                // once does not cause a busy loop.
                cp.shutdown.park(RECONNECT_MIN);
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not reach the tunnel; retrying");
                cp.shutdown.park(backoff);
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
}

/// Serves one connection to the tunnel until it closes.
pub(crate) fn serve(cp: &Arc<Cp>, stream: UnixStream) -> anyhow::Result<()> {
    let writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    let drainer = cp.clone();
    let drain = std::thread::spawn(move || {
        drainer
            .link
            .drain_to(&drainer.outbox, writer, || drainer.shutdown.stopping())
    });

    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<TunToCp>(&line) else {
            tracing::warn!("unparseable line from the tunnel: {line:?}");
            continue;
        };
        // A message that fails to apply is logged and skipped, so it cannot
        // end the connection that carries the heartbeat and stop control.
        if let Err(err) = cp.on_tunnel_message(msg) {
            tracing::warn!(error = %err, "failed to handle a message from the tunnel");
        }
    }

    cp.link.close(&cp.outbox);
    // Every device connection ended with the link, and `tunneld` sends no
    // `ConnectionGone` for them.
    cp.apps.link_lost();
    let _ = drain.join();
    Ok(())
}

impl Cp {
    /// Handles one message from the tunnel link. The full dispatch (the
    /// `frame.kind` arms, their worker threads, and the acknowledgements they
    /// publish) is in `commands.rs`. This method stays on `Cp` only because
    /// `link.rs`'s `serve` calls it by this name.
    fn on_tunnel_message(self: &Arc<Self>, msg: TunToCp) -> anyhow::Result<()> {
        commands::dispatch(self, msg)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::{mpsc, Arc, Barrier};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Link, Outbox};

    /// The deadline for the drainer to return, well inside the `DRAIN_PARK`
    /// interval (`outbox.rs`, private, 250ms) after which the drainer returns
    /// without any notification. `Outbox::take_batch` discards
    /// `wait_timeout`'s `WaitTimeoutResult` and keeps only the guard, so code
    /// outside `Outbox` can distinguish a wake by notification from an
    /// elapsed park only by timing. `Outbox`'s public surface therefore
    /// permits no version of this test without a timing margin.
    ///
    /// The 100ms value leaves a wide margin on both sides. A notification
    /// wakes an uncontended condvar in well under a millisecond even on a
    /// loaded machine, about two orders of magnitude below the deadline. The
    /// mutated path (`close` without `outbox.wake()`) takes about 250ms,
    /// 150ms above the deadline, so that mutation fails as a timeout, not as
    /// a near miss.
    const PROMPT_BUDGET: Duration = Duration::from_millis(100);

    /// The interval at which `close()` is repeated while the test waits for
    /// the drainer. `Condvar::notify_all` wakes only a thread already parked
    /// in `wait_timeout`. A notification sent before the drainer has
    /// registered as a waiter is lost, and nothing repeats it. A single
    /// `close()` sent after one fixed sleep failed this way on a loaded
    /// machine. Repeating `close()` at this interval replaces the requirement
    /// "the sleep must exceed the unmeasurable gap between the barrier and
    /// the park" with "one of about 100 attempts must arrive while the
    /// drainer is parked". When the first attempt succeeds, which is the
    /// usual case, the repetition costs nothing.
    const RENOTIFY_INTERVAL: Duration = Duration::from_millis(1);

    /// `Link::close` calls `outbox.wake()` so a parked drainer returns at
    /// once rather than after `DRAIN_PARK`.
    /// The integration suite cannot distinguish the two, because every
    /// timeout in it is long compared with 250ms (`QUIET_TIMEOUT` in
    /// `testing.rs` is 5s). This test checks the prompt return directly, as
    /// the inline tests in `registry_gate.rs` check that `try_with` does not
    /// block.
    ///
    /// A `Barrier` proves that the drainer's `stop` closure, which
    /// `take_batch` evaluates just before it parks on the condvar, has run
    /// once. That excludes the larger and more variable delay of spawning and
    /// first scheduling the thread. It does **not** prove the drainer has
    /// registered as a condvar waiter. `Outbox` exposes no signal that a
    /// caller can observe once the drainer is parked, so the few instructions
    /// between the closure returning and `wait_timeout` parking are a gap
    /// this test cannot observe. A single `close()` after a fixed sleep across
    /// that gap has lost its wakeup on a loaded machine, so `close()` is
    /// repeated every `RENOTIFY_INTERVAL` until the drainer returns or
    /// `PROMPT_BUDGET` runs out. Only one repetition needs to arrive after
    /// the drainer parks.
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
                // Only the first call waits on the barrier. A later call (after
                // a spurious wake, or after the park elapses) must not block on
                // a barrier the main thread no longer waits on.
                if !drainer_synced.swap(true, Ordering::SeqCst) {
                    drainer_barrier.wait();
                }
                drainer_link.is_closed()
            });
            // A `None` batch means `take_batch` returned because the stop
            // closure returned true, not because a batch was queued. That is
            // the expected result for an outbox that was never published to.
            let _ = tx.send(batch.is_none());
        });

        // Blocks until the drainer's stop closure has run once. The drainer is
        // then about to call `wait_timeout` but is not provably parked in it
        // (the test's doc comment describes that remaining gap).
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

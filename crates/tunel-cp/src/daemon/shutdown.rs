//! The daemon's stop signal: one flag, and a timed park that returns early
//! when the flag is set.
//!
//! Every loop that could outlive `run` calls [`Shutdown::stopping`] between
//! iterations and [`Shutdown::park`] in place of a sleep, so a stop request
//! ends the loop at once rather than at the end of its interval.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub(crate) struct Shutdown {
    /// Set once, when the daemon receives a stop request.
    flag: AtomicBool,
    /// Serialises setting the flag with a parking thread's check of it.
    /// Without it, a thread could check the flag, then the flag is set and
    /// the notification sent, and the thread then waits its full interval.
    wait: Mutex<()>,
    cv: Condvar,
}

impl Shutdown {
    pub(super) fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            wait: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    /// Sets the flag and wakes every parked thread.
    pub(super) fn request(&self) {
        {
            // The store happens under the mutex that `park` holds while it
            // checks the flag, so no thread can start waiting after it.
            let _guard = self.wait.lock().expect("shutdown lock");
            self.flag.store(true, Ordering::SeqCst);
        }
        self.cv.notify_all();
    }

    pub(super) fn stopping(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Blocks for `timeout`, or until the flag is set, whichever comes first.
    pub(super) fn park(&self, timeout: Duration) {
        let guard = self.wait.lock().expect("shutdown lock");
        if self.flag.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.cv.wait_timeout(guard, timeout);
    }
}

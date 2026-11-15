//! The bounds on the stale-schema refusal cool-off.
//!
//! `tests/version.rs` proves the cool-off engages on the wire — the first
//! refusal carries the sentence, the one straight after it is closed before
//! msg2. What it cannot prove without sleeping is that the note ever stops
//! being true, or that the set holding the notes has a ceiling. Both are
//! properties of `RecentRefusals` alone, and it takes `now` as an argument so
//! they can be measured rather than waited for.

use std::time::{Duration, Instant};
use tunneld::app::RecentRefusals;

const WINDOW: Duration = Duration::from_secs(30);

fn key(n: u8) -> Vec<u8> {
    vec![n; 32]
}

/// A note is not permanent. Without an expiry a device that upgrades in a way
/// the server never sees — a reinstall keeping its keys, say — would be stuck
/// behind a note nothing ever clears, and the sentence would never be offered
/// again to an app that came back still stale.
#[test]
fn a_note_stops_being_recent_once_the_window_has_passed() {
    let refusals = RecentRefusals::new(WINDOW, 32);
    let t0 = Instant::now();
    refusals.note(&key(1), t0);

    assert!(
        refusals.is_recent(&key(1), t0 + WINDOW - Duration::from_millis(1)),
        "a note went stale before its window was up"
    );
    assert!(
        !refusals.is_recent(&key(1), t0 + WINDOW),
        "a note outlived its window, so the sentence is never offered again"
    );
}

/// A key nobody noted is not recent, whatever else is in the set — the cheap
/// close must never be reachable for a device that has not already had the
/// message.
#[test]
fn a_key_that_was_never_noted_is_not_recent() {
    let refusals = RecentRefusals::new(WINDOW, 32);
    let t0 = Instant::now();
    refusals.note(&key(1), t0);

    assert!(
        !refusals.is_recent(&key(2), t0),
        "a device that has never been refused would be closed before msg2, \
         so it would never receive the sentence at all"
    );
}

/// The set has a ceiling, and it sheds the oldest to keep it. The primary
/// bound is that only an enrolled key is ever noted; this is the backstop
/// under it, and a backstop nothing counts is a backstop nothing checks.
#[test]
fn the_set_is_capped_and_evicts_the_oldest() {
    let refusals = RecentRefusals::new(WINDOW, 4);
    let t0 = Instant::now();
    // Ten distinct keys, all inside one window so nothing expires: the cap is
    // the only thing that can hold the size down.
    for n in 0..10u8 {
        refusals.note(&key(n), t0 + Duration::from_millis(u64::from(n)));
    }

    assert_eq!(refusals.len(), 4, "the set grew past its cap");
    let now = t0 + Duration::from_millis(9);
    for n in 6..10u8 {
        assert!(
            refusals.is_recent(&key(n), now),
            "eviction dropped key {n}, which is one of the four newest"
        );
    }
    for n in 0..6u8 {
        assert!(
            !refusals.is_recent(&key(n), now),
            "key {n} survived eviction ahead of a newer one"
        );
    }
}

/// Re-noting a key already held is not a new entry — a device refused again
/// after its window expires must not consume another slot each time.
#[test]
fn re_noting_a_held_key_does_not_grow_the_set() {
    let refusals = RecentRefusals::new(WINDOW, 4);
    let t0 = Instant::now();
    for n in 0..100u8 {
        refusals.note(&key(1), t0 + Duration::from_millis(u64::from(n)));
    }

    assert_eq!(refusals.len(), 1, "one device took more than one slot");
}

/// Expiry sweeps on write, so a set nobody reads does not sit on entries that
/// stopped meaning anything hours ago.
#[test]
fn noting_expires_what_has_aged_out() {
    let refusals = RecentRefusals::new(WINDOW, 32);
    let t0 = Instant::now();
    for n in 0..8u8 {
        refusals.note(&key(n), t0);
    }
    assert_eq!(refusals.len(), 8);

    refusals.note(&key(200), t0 + WINDOW);
    assert_eq!(
        refusals.len(),
        1,
        "entries older than the window were kept alive by a later write"
    );
}

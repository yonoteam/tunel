//! Wire tests in `tests/version.rs` check the first stale-schema refusal and early closure
//! on the next attempt. Inject `now` into `RecentRefusals` here to test expiry and storage
//! bounds without elapsed-time waits.

use std::time::{Duration, Instant};
use tunneld::app::RecentRefusals;

const WINDOW: Duration = Duration::from_secs(30);

fn key(n: u8) -> Vec<u8> {
    vec![n; 32]
}

/// Expire refusal notes so a device retaining its keys after reinstall can receive the
/// explanatory message again if it still has a stale schema.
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

/// Early closure before msg2 is allowed only after that device has received a refusal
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

/// Only enrolled keys are recorded, and a separate cap evicts the oldest notes. Check that
/// cap independently of enrolment admission.
#[test]
fn the_set_is_capped_and_evicts_the_oldest() {
    let refusals = RecentRefusals::new(WINDOW, 4);
    let t0 = Instant::now();
    // Keep every inserted note inside one window to isolate capacity eviction from expiry.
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

/// Repeated refusals for one key must reuse its slot rather than grow storage.
#[test]
fn re_noting_a_held_key_does_not_grow_the_set() {
    let refusals = RecentRefusals::new(WINDOW, 4);
    let t0 = Instant::now();
    for n in 0..100u8 {
        refusals.note(&key(1), t0 + Duration::from_millis(u64::from(n)));
    }

    assert_eq!(refusals.len(), 1, "one device took more than one slot");
}

/// Sweep expired entries on write even when no lookup occurs.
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

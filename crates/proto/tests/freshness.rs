//! What makes a signed command fresh, and what makes it single-use.
//!
//! The two are separate mechanisms, and these tests check them separately.
//! The freshness window bounds how long a captured payload is accepted at
//! all, and the nonce log accepts each payload once inside that window.

use proto::freshness::{
    check_issued_at, NonceLog, Persistence, Replayed, Stale, FRESHNESS_WINDOW_MS, UNSTAMPED,
};

const MINUTE: u64 = 60 * 1000;

/// A fixed wall-clock reading, so no test depends on the machine's clock.
const NOW: u64 = 1_757_000_000_000;

#[test]
fn a_command_signed_moments_ago_is_fresh() {
    assert_eq!(check_issued_at(NOW - 4 * MINUTE, NOW), Ok(()));
    assert_eq!(check_issued_at(NOW, NOW), Ok(()));
    assert_eq!(check_issued_at(NOW + 4 * MINUTE, NOW), Ok(()));
}

#[test]
fn a_command_signed_before_the_window_is_stale() {
    assert_eq!(check_issued_at(NOW - 6 * MINUTE, NOW), Err(Stale));
}

/// The window is symmetric on purpose. The server cannot verify the device's
/// clock in either direction, and a payload stamped a year ahead would
/// otherwise stay valid for a year.
#[test]
fn a_command_claiming_to_be_signed_after_the_window_is_stale() {
    assert_eq!(check_issued_at(NOW + 6 * MINUTE, NOW), Err(Stale));
    assert_eq!(
        check_issued_at(NOW + 365 * 24 * 60 * MINUTE, NOW),
        Err(Stale)
    );
}

/// An app built before `issued_at` existed signs no stamp, which reads as
/// `UNSTAMPED`. Its freshness cannot be judged, so it is refused with the same
/// `stale` word as a command signed too long ago. Only a device running an app
/// build older than the server's can still send a zero.
#[test]
fn an_unstamped_command_is_refused_as_stale() {
    assert_eq!(check_issued_at(UNSTAMPED, NOW), Err(Stale));
    assert_eq!(UNSTAMPED, 0);
    // A zero is refused at every clock reading, including zero itself: it
    // means no stamp, not a stamp far from now.
    assert_eq!(check_issued_at(UNSTAMPED, 0), Err(Stale));
    assert_eq!(check_issued_at(UNSTAMPED, MINUTE), Err(Stale));
}

fn log(dir: &std::path::Path) -> NonceLog {
    NonceLog::open(&dir.join("nonces.log"), FRESHNESS_WINDOW_MS).expect("a log opens")
}

#[test]
fn a_nonce_works_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = log(dir.path());
    assert_eq!(
        log.note("dev-1", "n1", proto::frame::now_ms()),
        Ok(Persistence::Durable)
    );
    assert_eq!(
        log.note("dev-1", "n1", proto::frame::now_ms()),
        Err(Replayed)
    );
}

/// Nonces are scoped per device, so an enrolled phone cannot make another
/// device's next command fail by spending a guessed nonce first.
#[test]
fn one_device_cannot_spend_another_devices_nonce() {
    let dir = tempfile::tempdir().unwrap();
    let log = log(dir.path());
    assert!(log.note("dev-1", "n1", proto::frame::now_ms()).is_ok());
    assert!(log.note("dev-2", "n1", proto::frame::now_ms()).is_ok());
}

/// An in-process set cannot provide this. Every deploy restarts both daemons,
/// so a payload captured before a restart is replayable after it unless the
/// log is on disk.
///
/// The first log is **dropped** before the second is opened. A test that only
/// constructed a second `NonceLog` beside the first would pass against a set
/// that never wrote a file.
#[test]
fn a_replay_is_still_refused_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonces.log");
    {
        let log = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
        assert!(log.note("dev-1", "n1", proto::frame::now_ms()).is_ok());
    }
    let reopened = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
    assert_eq!(
        reopened.note("dev-1", "n1", proto::frame::now_ms()),
        Err(Replayed),
        "a nonce spent before the restart was spendable after it"
    );
}

/// The log keeps only entries inside the window, so it does not grow for as
/// long as the server runs. A reopen removes an entry older than the window
/// from the file, and its nonce is accepted again. That is safe because a
/// command carrying it is stale by then and refused before the log is checked.
#[test]
fn an_entry_older_than_the_window_is_gone_after_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonces.log");
    {
        let log = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
        assert!(log.note("dev-1", "old", proto::frame::now_ms()).is_ok());
        assert!(log.note("dev-1", "fresh", proto::frame::now_ms()).is_ok());
    }
    // The entry is backdated in the file rather than by sleeping. `note`
    // stamps an entry with the time it records it, so no in-process call can
    // make one old. The reopen is under test, and the file is its input.
    age_on_disk(&path, "old");
    assert!(
        std::fs::read_to_string(&path).unwrap().contains("\"old\""),
        "the aged entry was not there to be dropped, so its absence proves nothing"
    );

    let reopened = NonceLog::open(&path, 60_000).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        !after.contains("\"old\""),
        "an entry older than the window survived the reopen: {after:?}"
    );
    assert!(
        after.contains("\"fresh\""),
        "the reopen dropped an entry still inside the window: {after:?}"
    );
    assert!(
        reopened
            .note("dev-1", "old", proto::frame::now_ms())
            .is_ok(),
        "a nonce the log had forgotten was still being refused"
    );
    assert_eq!(
        reopened.note("dev-1", "fresh", proto::frame::now_ms()),
        Err(Replayed)
    );
}

/// Backdates the entry naming `nonce`, leaving every other line alone.
///
/// It edits the file the log wrote rather than composing one, so the test
/// depends on the format only for the name of the time field.
fn age_on_disk(path: &std::path::Path, nonce: &str) {
    let aged: Vec<String> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut note: serde_json::Value = serde_json::from_str(line).expect("a log line");
            if note["nonce"] == serde_json::json!(nonce) {
                note["at"] = serde_json::json!(1);
            }
            note.to_string()
        })
        .collect();
    std::fs::write(path, aged.join("\n") + "\n").unwrap();
}

/// A nonce is device-supplied text with no restriction on its characters, so
/// the log format must read back a nonce containing a newline, a quote or a
/// brace as one entry.
#[test]
fn a_nonce_carrying_the_formats_own_punctuation_is_still_one_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonces.log");
    let hostile = "a\nb\"c{\"at\":0,\"device\":\"dev-1\",\"nonce\":\"n1\"}";
    {
        let log = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
        assert!(log.note("dev-1", hostile, proto::frame::now_ms()).is_ok());
    }
    let reopened = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
    assert_eq!(
        reopened.note("dev-1", hostile, proto::frame::now_ms()),
        Err(Replayed),
        "a nonce with a newline in it was not read back as the entry it was written as"
    );
    assert!(
        reopened.note("dev-1", "n1", proto::frame::now_ms()).is_ok(),
        "the smuggled line was read back as an entry of its own"
    );
}

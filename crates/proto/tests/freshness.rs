//! What makes a signed command fresh, and what makes it single-use.
//!
//! The two are separate mechanisms answering separate questions, and these
//! tests keep them separate: a window says how long a captured payload is worth
//! anything at all, and the log says that inside that window it works once.

use proto::freshness::{
    check_issued_at, NonceLog, Persistence, Replayed, Stale, FRESHNESS_WINDOW_MS, UNSTAMPED,
};

const MINUTE: u64 = 60 * 1000;

/// A plausible wall clock, so nothing here depends on the machine's own.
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

/// Symmetric on purpose. A clock this server cannot check is not evidence in
/// either direction, and a payload stamped a year ahead would otherwise carry a
/// year of validity.
#[test]
fn a_command_claiming_to_be_signed_after_the_window_is_stale() {
    assert_eq!(check_issued_at(NOW + 6 * MINUTE, NOW), Err(Stale));
    assert_eq!(
        check_issued_at(NOW + 365 * 24 * 60 * MINUTE, NOW),
        Err(Stale)
    );
}

/// An app older than the field signs no `issued_at` at all, and the zero that
/// leaves is a command whose freshness cannot be judged — so it is refused,
/// under the same word as one signed too long ago. It was carried for one
/// release so that the server and the app could be deployed in either order;
/// that release has shipped, and the only device that can still send a zero is
/// one running a build older than the server's.
#[test]
fn an_unstamped_command_is_refused_as_stale() {
    assert_eq!(check_issued_at(UNSTAMPED, NOW), Err(Stale));
    assert_eq!(UNSTAMPED, 0);
    // Refused whatever the clock says, so nothing here rests on the machine's
    // own: a zero is not a reading that happens to be far from now, it is the
    // absence of one.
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

/// Two devices are two namespaces: an enrolled phone must not be able to make
/// another device's next command fail by guessing its nonce.
#[test]
fn one_device_cannot_spend_another_devices_nonce() {
    let dir = tempfile::tempdir().unwrap();
    let log = log(dir.path());
    assert!(log.note("dev-1", "n1", proto::frame::now_ms()).is_ok());
    assert!(log.note("dev-2", "n1", proto::frame::now_ms()).is_ok());
}

/// The property an in-process set cannot have. Every deploy restarts both
/// daemons, so a payload captured before one is replayable after it unless the
/// log is on disk — which is exactly the window an attacker holding one has
/// the most time to use.
///
/// The first log is **dropped** before the second is opened. A test that merely
/// constructed a second `NonceLog` beside the first would pass against a set
/// that never touched a file.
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

/// The other half of durability: the log is bounded by the window, so it cannot
/// grow for as long as the server runs. An entry older than the window is gone
/// from the file after a reopen, and the nonce is usable again — which is
/// sound, because a command carrying it is stale by then and refused before the
/// log is ever consulted.
#[test]
fn an_entry_older_than_the_window_is_gone_after_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonces.log");
    {
        let log = NonceLog::open(&path, FRESHNESS_WINDOW_MS).unwrap();
        assert!(log.note("dev-1", "old", proto::frame::now_ms()).is_ok());
        assert!(log.note("dev-1", "fresh", proto::frame::now_ms()).is_ok());
    }
    // Aged on disk rather than by sleeping. `note` keeps an entry from the
    // moment it takes it, so nothing a test can do in-process makes one old;
    // what is under test is the reopen, and the file is the reopen's input.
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
/// It reads the file the log wrote rather than composing one, so the only thing
/// this test knows about the format is which field carries the time.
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

/// A nonce is the device's own bytes and nothing bounds what is in it, so the
/// format must survive one carrying a newline, a quote or a brace.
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

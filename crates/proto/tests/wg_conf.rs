//! `wg0.conf` surgery: removing exactly one `[Peer]` and nothing else.
//!
//! This file is edited by root, in place, on a live server whose WireGuard
//! interface is the only way the operator reaches the machine. Every property
//! here is about *not* damaging it: one block goes, every other byte stays
//! where it was, and a key that is not there changes nothing at all.

use proto::wg_conf::{peer_enrolled_at, remove_peer_block};

/// The shape `tunneld wg-enroll` actually writes: a labelled comment line
/// above each `[Peer]`, a blank line separating blocks, and an `[Interface]`
/// section first.
fn conf() -> String {
    "[Interface]\n\
     Address = 10.7.0.1/24\n\
     PrivateKey = SERVERKEY\n\
     ListenPort = 51820\n\
     \n\
     # phone-a\n\
     [Peer]\n\
     PublicKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n\
     AllowedIPs = 10.7.0.2/32\n\
     \n\
     # phone-b enrolled 1725000000000\n\
     [Peer]\n\
     PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\n\
     AllowedIPs = 10.7.0.3/32\n\
     \n\
     # phone-c\n\
     [Peer]\n\
     PublicKey = CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC=\n\
     AllowedIPs = 10.7.0.4/32\n"
        .to_string()
}

const A: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const B: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=";
const C: &str = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC=";

/// Property: removing the middle peer takes its comment line with it and
/// leaves the two survivors byte-identical.
///
/// The comment matters as much as the block. `render_peer_block` writes a
/// label above every `[Peer]`, and the enrolment date goes in it —
/// a stray orphan comment would then sit above the *next* block and date it
/// wrongly, which is the one input the helper's reuse guard reads.
#[test]
fn removing_a_peer_takes_its_own_comment_and_nothing_else() {
    let out = remove_peer_block(&conf(), B).expect("B is in the file");
    assert!(!out.contains(B), "B's key survived: {out}");
    assert!(!out.contains("phone-b"), "B's comment was orphaned: {out}");
    assert!(out.contains(A) && out.contains("# phone-a"));
    assert!(out.contains(C) && out.contains("# phone-c"));
    assert!(out.starts_with("[Interface]\nAddress = 10.7.0.1/24\n"));
    // Exactly one block gone: two `[Peer]` headers left, and the interface
    // section untouched.
    assert_eq!(out.matches("[Peer]").count(), 2);
    assert_eq!(out.matches("[Interface]").count(), 1);
}

/// Property: removing the last peer leaves the file ending cleanly, and
/// removing the first leaves the interface section intact.
#[test]
fn the_first_and_last_peers_come_out_too() {
    let first = remove_peer_block(&conf(), A).expect("A is in the file");
    assert!(!first.contains(A) && !first.contains("# phone-a"));
    assert!(first.contains("ListenPort = 51820"));
    assert_eq!(first.matches("[Peer]").count(), 2);

    let last = remove_peer_block(&conf(), C).expect("C is in the file");
    assert!(!last.contains(C) && !last.contains("# phone-c"));
    assert_eq!(last.matches("[Peer]").count(), 2);
    assert!(last.ends_with('\n'), "the file must still end in a newline");
}

/// Property: a key that is not in the file returns `None` rather than a copy.
///
/// The distinction is the whole safety of the caller: a helper that wrote
/// back an unchanged file and reported success would tell the phone a peer
/// was removed while it was still there.
#[test]
fn an_unknown_key_changes_nothing_and_says_so() {
    assert!(remove_peer_block(&conf(), "ZZZZ=").is_none());
}

/// Property: matching is on the whole key, not a prefix. Two base64 keys can
/// share a long prefix, and removing the wrong peer disconnects a device
/// nobody asked about.
#[test]
fn a_prefix_of_a_real_key_matches_nothing() {
    let short = &A[..10];
    assert!(remove_peer_block(&conf(), short).is_none());
}

/// Property: the enrolment date is read from the comment above the matching
/// block, and only from that one.
///
/// The helper refuses a peer enrolled *after* the record's `last_seen_at`,
/// because an address freed by one revoke and reissued by `wg-enroll` would
/// otherwise let a stale record remove a stranger's peer. Reading the wrong
/// block's date is the same bug with extra steps.
#[test]
fn the_enrolment_date_comes_from_the_matching_block() {
    assert_eq!(peer_enrolled_at(&conf(), B), Some(1_725_000_000_000));
    // Undated blocks are every peer that exists on a server today.
    assert_eq!(peer_enrolled_at(&conf(), A), None);
    assert_eq!(peer_enrolled_at(&conf(), C), None);
    assert_eq!(peer_enrolled_at(&conf(), "ZZZZ="), None);
}

/// Property: a file with CRLF line endings, or no trailing newline, is not
/// corrupted. Neither is what this project writes, and both are what a hand
/// edit on someone else's machine produces.
#[test]
fn unusual_line_endings_survive() {
    let crlf = conf().replace('\n', "\r\n");
    let out = remove_peer_block(&crlf, B).expect("B is in the CRLF file");
    assert!(!out.contains(B));
    assert!(out.contains("\r\n"), "line endings were rewritten: {out:?}");
    assert!(out.contains(A) && out.contains(C));

    let no_trailing = conf().trim_end().to_string();
    let out = remove_peer_block(&no_trailing, C).expect("C is in the file");
    assert!(!out.contains(C));
    assert!(out.contains(B));
}

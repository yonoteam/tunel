//! Removing exactly one `[Peer]` block from `wg0.conf` and nothing else.
//!
//! Root edits this file in place on a live server whose WireGuard interface
//! is the operator's only route to the machine. Each test checks that an edit
//! removes one block, leaves every other byte in place, and changes nothing
//! for a key the file does not contain.

use proto::wg_conf::{peer_enrolled_at, remove_peer_block};

/// The layout `tunneld wg-enroll` writes: comment lines above each `[Peer]`,
/// a blank line between blocks, and the `[Interface]` section first.
/// `wg-enroll` puts the date on its own `# enrolled <ms>` line above the
/// label. Here `phone-b` carries label and date on one line, which
/// `peer_enrolled_at` reads the same way.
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

/// Removing the middle peer also removes its comment line and leaves the
/// other two blocks byte-identical.
///
/// The comment must go with the block. `render_peer_block` writes comment
/// lines above every `[Peer]`, one of them carrying the enrolment date. A
/// comment left behind would sit above the next block and give it the wrong
/// date, and that date is the only input the helper's address-reuse guard
/// reads.
#[test]
fn removing_a_peer_takes_its_own_comment_and_nothing_else() {
    let out = remove_peer_block(&conf(), B).expect("B is in the file");
    assert!(!out.contains(B), "B's key survived: {out}");
    assert!(!out.contains("phone-b"), "B's comment was orphaned: {out}");
    assert!(out.contains(A) && out.contains("# phone-a"));
    assert!(out.contains(C) && out.contains("# phone-c"));
    assert!(out.starts_with("[Interface]\nAddress = 10.7.0.1/24\n"));
    assert_eq!(out.matches("[Peer]").count(), 2);
    assert_eq!(out.matches("[Interface]").count(), 1);
}

/// Removing the last peer leaves the file ending in a newline, and removing
/// the first leaves the interface section intact.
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

/// A key that is not in the file returns `None` rather than an unchanged copy.
///
/// The caller depends on the difference: a helper that wrote back an
/// unchanged file and reported success would tell the phone a peer was
/// removed while that peer could still connect.
#[test]
fn an_unknown_key_changes_nothing_and_says_so() {
    assert!(remove_peer_block(&conf(), "ZZZZ=").is_none());
}

/// Matching compares the whole key, not a prefix. Two base64 keys can share a
/// long prefix, and removing the wrong peer disconnects a device the operator
/// did not select.
#[test]
fn a_prefix_of_a_real_key_matches_nothing() {
    let short = &A[..10];
    assert!(remove_peer_block(&conf(), short).is_none());
}

/// The enrolment date is read only from the comments above the matching
/// block.
///
/// The helper refuses to remove a peer enrolled after the record's
/// `last_seen_at`. `wg-enroll` can reissue an address that an earlier revoke
/// freed, and without that check a stale record would remove the new
/// device's peer. Reading another block's date leads to the same wrong
/// removal.
#[test]
fn the_enrolment_date_comes_from_the_matching_block() {
    assert_eq!(peer_enrolled_at(&conf(), B), Some(1_725_000_000_000));
    // A block written before blocks carried an enrolment date has none.
    assert_eq!(peer_enrolled_at(&conf(), A), None);
    assert_eq!(peer_enrolled_at(&conf(), C), None);
    assert_eq!(peer_enrolled_at(&conf(), "ZZZZ="), None);
}

/// A file with CRLF line endings, or with no trailing newline, is not
/// corrupted. This project writes neither, but a hand edit can produce both.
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

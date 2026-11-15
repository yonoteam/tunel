//! Editing `wg0.conf` in place, safely enough for root to do it on a live
//! server.
//!
//! This lives in `proto` because two very different callers need to agree
//! byte for byte on what a peer block *is*: `tunel-wg-helper`, which removes
//! one on a phone's instruction, and `tunneld`'s own desk command, which
//! removes one at the keyboard. Two implementations of "find the `[Peer]`
//! whose `PublicKey` is X" that agreed until one of them was edited would be
//! a way to disconnect the wrong device.
//!
//! **What a block is here.** A section runs from its `[Header]` line to the
//! line before the next header, and it *owns the run of comment lines
//! immediately above its own header*. That second half is not decoration.
//! `wg_enroll::render_peer_block` writes a label line above every `[Peer]` it
//! appends, and the enrolment date the removal guard reads lives in that
//! line. A removal that took the block and left the comment would leave an
//! orphan sitting above the *next* peer, dating a stranger's block with a
//! departed device's timestamp — and the guard that reads it would then be
//! reasoning from a lie.
//!
//! **Line endings are preserved exactly.** Nothing here normalizes; a file is
//! cut and rejoined at boundaries that already existed in it.

/// Splits `text` into lines that still carry their own terminators, so
/// rejoining a subset of them reproduces the original bytes exactly.
fn lines_with_endings(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            out.push(&text[start..=i]);
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn is_section_header(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('[') && t.ends_with(']') && t.len() > 2
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// The index at which the section headed at `header` begins, once the run of
/// comment lines directly above it is counted as part of it.
fn block_start(lines: &[&str], header: usize) -> usize {
    let mut start = header;
    while start > 0 && is_comment(lines[start - 1]) {
        start -= 1;
    }
    start
}

/// `(start, end)` line indices of every section in the file, in order, each
/// including its own leading comment run.
fn sections(lines: &[&str]) -> Vec<(usize, usize)> {
    let headers: Vec<usize> = (0..lines.len())
        .filter(|&i| is_section_header(lines[i]))
        .collect();
    let starts: Vec<usize> = headers.iter().map(|&h| block_start(lines, h)).collect();
    (0..headers.len())
        .map(|k| {
            let end = starts.get(k + 1).copied().unwrap_or(lines.len());
            (starts[k], end)
        })
        .collect()
}

/// Whether the section spanning `range` is a `[Peer]` whose `PublicKey` is
/// exactly `peer_pub`.
///
/// Whole-value equality, never a prefix or a substring: two base64 keys can
/// share a long prefix, and matching one loosely disconnects a device nobody
/// asked about.
fn is_peer_with_key(lines: &[&str], range: (usize, usize), peer_pub: &str) -> bool {
    let mut header_seen = false;
    for line in &lines[range.0..range.1] {
        if is_section_header(line) {
            if line.trim() != "[Peer]" {
                return false;
            }
            header_seen = true;
            continue;
        }
        if !header_seen || is_comment(line) {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("PublicKey") && value.trim() == peer_pub {
                return true;
            }
        }
    }
    false
}

/// `text` with the one `[Peer]` block naming `peer_pub` removed, or `None` if
/// no block names it.
///
/// **`None` is not "nothing needed doing".** A caller that treated an absent
/// key as success would write back an unchanged file and report to the phone
/// that a peer had been removed while it was still carrying traffic. The two
/// answers are kept apart here so the caller cannot merge them by accident.
pub fn remove_peer_block(text: &str, peer_pub: &str) -> Option<String> {
    let lines = lines_with_endings(text);
    let target = sections(&lines)
        .into_iter()
        .find(|&r| is_peer_with_key(&lines, r, peer_pub))?;
    let mut out = String::with_capacity(text.len());
    for (i, line) in lines.iter().enumerate() {
        if i < target.0 || i >= target.1 {
            out.push_str(line);
        }
    }
    Some(out)
}

/// The enrolment timestamp written in the comment above `peer_pub`'s block,
/// if that block carries one.
///
/// `None` covers two cases the caller must treat the same way: the peer is
/// not in the file, and the peer predates the dating of blocks. Every peer on
/// a server today is undated, so `None` cannot be read as suspicious — the
/// guard that uses this accepts an undated block and refuses only a block
/// positively dated after the record it is being removed for.
pub fn peer_enrolled_at(text: &str, peer_pub: &str) -> Option<u64> {
    let lines = lines_with_endings(text);
    let target = sections(&lines)
        .into_iter()
        .find(|&r| is_peer_with_key(&lines, r, peer_pub))?;
    lines[target.0..target.1]
        .iter()
        .take_while(|l| !is_section_header(l))
        .find_map(|l| {
            let (_, rest) = l.split_once("enrolled")?;
            rest.split_whitespace().next()?.parse::<u64>().ok()
        })
}

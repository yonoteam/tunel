//! Edits `wg0.conf` in place, with the checks root needs to do so on a live
//! server.
//!
//! The code is in `proto` because two callers must agree byte for byte on
//! the extent of a peer block: `tunel-wg-helper`, which removes one on a
//! phone's instruction, and `tunneld`'s desk command, which removes one at the
//! keyboard. Two implementations of finding the `[Peer]` whose `PublicKey` is
//! X could diverge after one was edited, and the divergence would disconnect
//! the wrong device.
//!
//! **The extent of a block.** A section runs from its `[Header]` line to the
//! line before the next header, and it *includes the comment lines
//! immediately above its own header*. That inclusion matters:
//! `wg_enroll::render_peer_block` writes a label line above every `[Peer]` it
//! appends, and the removal guard reads the enrolment date from that line. A
//! removal that left the comment would leave it above the *next* peer, giving
//! that peer the removed device's enrolment date, and the guard would then
//! read a wrong date for it.
//!
//! **Line endings are preserved exactly.** No line is normalized. The file is
//! cut and rejoined only at line boundaries it already had.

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

/// The index at which the section headed at `header` begins, including the
/// comment lines directly above the header.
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
/// share a long prefix, and a loose match would disconnect a device the
/// operator did not choose to remove.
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
/// **`None` does not mean that nothing needed doing.** A caller that treated
/// an absent key as success would write back an unchanged file and tell the
/// phone that a peer had been removed while that peer could still connect.
/// Returning `None` keeps the two outcomes distinct for the caller.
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
/// not in the file, or its block was written before blocks carried an
/// enrolment date. Undated peers are normal, so `None` is not suspicious. The
/// guard that uses this accepts an undated block and refuses only a block
/// dated after the record it is being removed for.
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

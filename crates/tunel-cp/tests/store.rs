use proto::frame::{Frame, PROTO_V};
use tunel_cp::store::{joined_body, split_record, TraceStore, MAX_DELIVER_BYTES};

fn frame(channel: &str, text: &str) -> Frame {
    Frame {
        v: PROTO_V,
        channel: channel.to_string(),
        model_id: Some("m1".to_string()),
        seq: 0,
        ts: 7,
        kind: "trace".to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({ "text": text })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Like `frame`, for tests that only care that something landed on a channel
/// and not what it said.
fn trace_frame(channel: &str, ts: u64) -> Frame {
    Frame {
        v: PROTO_V,
        channel: channel.to_string(),
        model_id: Some("m1".to_string()),
        seq: 0,
        ts,
        kind: "trace".to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({ "text": format!("frame-{ts}") })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn seq_is_assigned_per_channel_and_increases() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    assert_eq!(store.append(frame("trace/m1", "a")).unwrap().seq, 1);
    assert_eq!(store.append(frame("trace/m1", "b")).unwrap().seq, 2);
    assert_eq!(store.append(frame("control", "c")).unwrap().seq, 1);
    assert_eq!(store.append(frame("trace/m1", "d")).unwrap().seq, 3);
}

#[test]
fn range_returns_the_half_open_window_for_that_channel_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for t in ["a", "b", "c", "d"] {
        store.append(frame("trace/m1", t)).unwrap();
    }
    store.append(frame("trace/m2", "other")).unwrap();

    let got = store.range("trace/m1", 2, 4).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].seq, 2);
    assert_eq!(got[0].body.as_ref().unwrap()["text"], "b");
    assert_eq!(got[1].seq, 3);
}

#[test]
fn history_survives_reopening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        store.append(frame("trace/m1", "before")).unwrap();
    }
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    // Sequence continues rather than restarting, or the phone's scrollback breaks.
    assert_eq!(store.append(frame("trace/m1", "after")).unwrap().seq, 2);
    let got = store.range("trace/m1", 1, 3).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].body.as_ref().unwrap()["text"], "before");
}

#[test]
fn a_channel_name_with_a_slash_cannot_escape_the_store_directory() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    store.append(frame("trace/../../escape", "x")).unwrap();
    let stray = dir.path().parent().unwrap().join("escape.jsonl");
    assert!(!stray.exists(), "channel name escaped the store directory");
}

#[test]
fn channel_names_that_collide_under_the_old_flattener_stay_separate() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    // Under the old flattener both of these mapped to `trace_m1.jsonl`.
    store.append(frame("trace/m1", "a")).unwrap();
    store.append(frame("trace_m1", "b")).unwrap();
    store.append(frame("trace/m1", "a2")).unwrap();

    let slash = store.range("trace/m1", 1, 100).unwrap();
    let underscore = store.range("trace_m1", 1, 100).unwrap();

    assert_eq!(slash.len(), 2);
    assert_eq!(slash[0].seq, 1);
    assert_eq!(slash[0].channel, "trace/m1");
    assert_eq!(slash[0].body.as_ref().unwrap()["text"], "a");

    assert_eq!(underscore.len(), 1);
    assert_eq!(underscore[0].seq, 1);
    assert_eq!(underscore[0].channel, "trace_m1");
    assert_eq!(underscore[0].body.as_ref().unwrap()["text"], "b");
}

#[test]
fn a_torn_trailing_line_does_not_swallow_the_next_frame() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();

    // Simulate a write interrupted mid-line (e.g. the resident being
    // SIGKILLed): a partial JSON fragment with no trailing newline, written
    // directly rather than through the store.
    let path = dir.path().join("trace_m1.jsonl");
    std::fs::write(&path, b"{\"partial\":").unwrap();

    let appended = store.append(frame("trace_m1", "recovered")).unwrap();
    assert_eq!(appended.seq, 1);

    let got = store.range("trace_m1", 1, 100).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].body.as_ref().unwrap()["text"], "recovered");
}

#[cfg(unix)]
#[test]
fn the_store_directory_is_private_to_the_control_plane() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    TraceStore::open(&root, u64::MAX).unwrap();
    let mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "residents must not be able to read the traces");
}

/// A trace record can be any size the harness makes it, and a reply is capped
/// by frame *count* alone until this. The link to the phone refuses a message
/// over 64KiB and the session fails on one, taking the WebSocket down — so a
/// few hundred real records were enough to turn "expand the gap" into "the app
/// disconnects", every time, which meant a gap could never be expanded at all.
#[test]
fn a_history_page_stays_under_the_byte_budget_and_the_pages_cover_the_range() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    // Each frame is ~1KiB of body, so a byte budget of 8KiB is several frames
    // and the whole range is several pages.
    let big = "x".repeat(1024);
    for _ in 0..40 {
        store.append(frame("trace/m1", &big)).unwrap();
    }
    let max_bytes = 8 * 1024;

    let mut seen: Vec<u64> = Vec::new();
    let mut from = 1;
    let mut pages = 0;
    while from <= 40 {
        let page = store
            .range_page("trace/m1", from, 41, 0, 512, max_bytes)
            .unwrap();
        assert!(!page.is_empty(), "a page of a non-empty range was empty");
        let bytes: usize = page
            .iter()
            .map(|f| serde_json::to_string(f).unwrap().len())
            .sum();
        assert!(
            bytes <= max_bytes,
            "a page of {bytes} bytes would fail the session at the phone"
        );
        pages += 1;
        from = page.last().unwrap().seq + 1;
        seen.extend(page.iter().map(|f| f.seq));
    }

    assert!(pages > 1, "the range fit in one page, so nothing was paged");
    // No gaps and no duplicates: the walk is what the phone's scrollback is
    // rebuilt from, and either one would show as missing or repeated output.
    assert_eq!(seen, (1..=40).collect::<Vec<u64>>());
}

/// A record larger than `MAX_DELIVER_BYTES` cannot be sent whole and cannot
/// be skipped silently: skipping it leaves a hole the phone would read as a
/// lost frame. It now travels in pieces that stay at its own sequence — the
/// marker is reserved for a record past `MAX_CHUNKED_BYTES` — and a caller
/// resumes inside it with `from_part` rather than losing what it has not yet
/// fetched.
///
/// The page budget here (`4096`) is deliberately far smaller than a single
/// piece: a page's own byte budget and the per-piece split ceiling are
/// different quantities, and a piece must not shrink to fit whatever budget
/// happens to be asked for. If it did, this same record would cut at a
/// different offset depending on how large a page the caller requested —
/// disagreeing with the live path, which always cuts to `MAX_DELIVER_BYTES`
/// regardless of who is asking or how.
#[test]
fn a_record_too_large_for_one_page_is_split_and_the_walk_resumes_inside_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    let big = "x".repeat(MAX_DELIVER_BYTES + 20_000);
    store.append(frame("trace/m1", &big)).unwrap();
    store.append(frame("trace/m1", "small")).unwrap();

    let tiny_page_budget = 4096;
    let mut collected: Vec<Frame> = Vec::new();
    let (mut seq, mut part) = (1u64, 0u32);
    for _ in 0..64 {
        let page = store
            .range_page("trace/m1", seq, 3, part, 512, tiny_page_budget)
            .unwrap();
        if page.is_empty() {
            break;
        }
        let last = page.last().unwrap().clone();
        collected.extend(page);
        match (last.part, last.parts) {
            (Some(p), Some(n)) if p + 1 < n => {
                seq = last.seq;
                part = p + 1;
            }
            _ => {
                seq = last.seq + 1;
                part = 0;
            }
        }
    }

    let pieces: Vec<Frame> = collected.iter().filter(|f| f.seq == 1).cloned().collect();
    assert!(
        pieces.len() > 1,
        "a record over MAX_DELIVER_BYTES must not fit one piece"
    );
    let n = pieces[0]
        .parts
        .expect("a split piece names how many there are");
    assert_eq!(
        pieces.len(),
        n as usize,
        "no gap and no repeat among the pieces"
    );
    assert!(
        pieces
            .iter()
            .enumerate()
            .all(|(i, f)| f.part == Some(i as u32)),
        "the pieces are 0..n exactly once, in order"
    );
    for p in &pieces {
        let size = serde_json::to_string(p).unwrap().len();
        assert!(
            size <= MAX_DELIVER_BYTES,
            "a piece of {size} bytes exceeds the shared per-piece ceiling"
        );
    }
    let first_size = serde_json::to_string(&pieces[0]).unwrap().len();
    assert!(
        first_size > tiny_page_budget * 4,
        "the first piece was {first_size} bytes: shrunk toward the tiny page \
         budget instead of cut to the shared per-piece ceiling"
    );
    assert_eq!(
        joined_body(&pieces),
        Some(serde_json::json!({ "text": big })),
        "the pieces rejoin to exactly what was appended"
    );

    // And the walk reaches the record after it once every piece is accounted for.
    let small = collected
        .iter()
        .find(|f| f.seq == 2)
        .expect("the walk carries on past the split record");
    assert_eq!(small.body.as_ref().unwrap()["text"], "small");
}

/// `from_part` names a resume point inside the record at `from_seq`. If that
/// record is absent from disk — a gap between what was written and what a
/// caller asks for, or an unsigned `range_request` naming a `from_part` that
/// never matched anything real — the record that actually leads the range is
/// a different one, and none of its pieces have been sent yet. Applying the
/// stale skip anyway silently drops that record's leading pieces with no gap
/// ever announced to the phone.
#[test]
fn from_part_is_not_applied_to_a_record_other_than_from_seq() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();

    // Write directly to the channel file, bypassing `append`'s sequencing,
    // so the record on disk sits at seq 5 while nothing at all was ever
    // written at seq 1 — the gap `from_seq` can land in.
    let big = "x".repeat(MAX_DELIVER_BYTES + 20_000);
    let mut f = frame("trace/m1", &big);
    f.seq = 5;
    let path = store.channel_path("trace/m1");
    std::fs::write(&path, format!("{}\n", serde_json::to_string(&f).unwrap())).unwrap();

    // from_part=2 would be a legitimate resume point for a split record at
    // from_seq=1 — but no such record exists. It must not be applied to
    // seq 5's own pieces just because seq 5 is what the range happens to
    // find first.
    let page = store.range_page("trace/m1", 1, 100, 2, 512, 4096).unwrap();

    assert_eq!(page[0].seq, 5);
    assert_eq!(
        page[0].part,
        Some(0),
        "the record at from_seq was absent; from_part must not skip the \
         leading pieces of a different record"
    );
}

#[test]
fn removing_a_channel_deletes_its_file_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    store.append(trace_frame("trace/m1", 1)).unwrap();
    let path = store.channel_path("trace/m1");
    assert!(path.exists());

    store.remove_channel("trace/m1").unwrap();
    assert!(!path.exists());
    // Already gone is the outcome asked for, not a failure.
    store.remove_channel("trace/m1").unwrap();
}

#[test]
fn a_history_page_is_still_capped_by_frame_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for _ in 0..20 {
        store.append(frame("trace/m1", "tiny")).unwrap();
    }
    let page = store.range_page("trace/m1", 1, 21, 0, 5, 1 << 20).unwrap();
    assert_eq!(page.len(), 5);
    assert_eq!(page[0].seq, 1);
    assert_eq!(page[4].seq, 5);
}

#[test]
fn seq_bounds_reports_nothing_for_a_channel_that_has_never_been_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    store.append(frame("trace/m1", "a")).unwrap();

    // A channel with no file at all, and one whose file exists but holds
    // nothing parseable, are both "the store has none of this" — not seq 0,
    // which is a real sequence a caller would then ask for.
    assert_eq!(store.seq_bounds("trace/never").unwrap(), None);
    std::fs::write(store.channel_path("trace/torn"), b"{\"partial\":").unwrap();
    assert_eq!(store.seq_bounds("trace/torn").unwrap(), None);
}

#[test]
fn seq_bounds_reports_the_first_and_last_sequence_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for t in ["a", "b", "c", "d", "e"] {
        store.append(frame("trace/m1", t)).unwrap();
    }
    assert_eq!(store.seq_bounds("trace/m1").unwrap(), Some((1, 5)));

    // A channel whose lowest sequence is not 1: written directly so the
    // sequencing in `append` cannot supply the answer. A store that reported
    // a constant 1 as the low bound would name records that do not exist,
    // and the phone would ask for a span that can never be filled.
    let path = store.channel_path("trace/m2");
    let mut text = String::new();
    for seq in 7..=9u64 {
        let mut f = frame("trace/m2", "x");
        f.seq = seq;
        text.push_str(&serde_json::to_string(&f).unwrap());
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
    assert_eq!(store.seq_bounds("trace/m2").unwrap(), Some((7, 9)));
}

#[test]
fn a_tail_page_carries_the_newest_records_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 1..=10 {
        store.append(frame("trace/m1", &format!("r{i}"))).unwrap();
    }

    let got = store.tail_page("trace/m1", 0, 3, 512, 1 << 20).unwrap();
    let texts: Vec<String> = got
        .iter()
        .map(|f| f.body.as_ref().unwrap()["text"].as_str().unwrap().into())
        .collect();
    assert_eq!(
        texts,
        vec!["r8".to_string(), "r9".into(), "r10".into()],
        "the tail is the newest records, delivered oldest-first"
    );
    assert_eq!(
        got.iter().map(|f| f.seq).collect::<Vec<_>>(),
        vec![8, 9, 10]
    );

    // `after_seq` is an exclusive floor: a caller that already holds through
    // seq 9 must not be handed seq 9 again.
    let got = store.tail_page("trace/m1", 9, 3, 512, 1 << 20).unwrap();
    assert_eq!(got.iter().map(|f| f.seq).collect::<Vec<_>>(), vec![10]);
}

#[test]
fn a_tail_larger_than_the_channel_returns_everything() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 1..=4 {
        store.append(frame("trace/m1", &format!("r{i}"))).unwrap();
    }

    let got = store.tail_page("trace/m1", 0, 100, 512, 1 << 20).unwrap();
    assert_eq!(
        got.iter().map(|f| f.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    // And a channel with nothing in it answers with nothing rather than failing.
    assert!(store
        .tail_page("trace/never", 0, 100, 512, 1 << 20)
        .unwrap()
        .is_empty());
}

/// A tail counts *records*, and a record over the frame ceiling reaches the
/// phone as several frames sharing its sequence. Counting frames instead would
/// cut the boundary record in half: the phone would receive pieces that can
/// never be rejoined and would render the largest thing a resident did as a
/// blank.
#[test]
fn a_tail_never_splits_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    let big = "x".repeat(MAX_DELIVER_BYTES + 20_000);
    store.append(frame("trace/m1", "before")).unwrap();
    store.append(frame("trace/m1", &big)).unwrap();

    // A tail of one lands exactly on the record that travels in pieces.
    let got = store.tail_page("trace/m1", 0, 1, 512, 1 << 20).unwrap();
    assert!(
        got.iter().all(|f| f.seq == 2),
        "a tail of one record reached back into the record before it"
    );
    assert!(got.len() > 1, "the fixture record must not fit one frame");
    let n = got[0]
        .parts
        .expect("a split piece names how many there are");
    assert_eq!(
        got.len(),
        n as usize,
        "the tail carried {} of {n} pieces: a record was delivered in half",
        got.len()
    );
    assert!(
        got.iter()
            .enumerate()
            .all(|(i, f)| f.part == Some(i as u32)),
        "the pieces are 0..n exactly once, in order"
    );
    assert_eq!(
        joined_body(&got),
        Some(serde_json::json!({ "text": big })),
        "the pieces rejoin to exactly what was appended"
    );

    // The same holds when the boundary record is followed by more: a tail of
    // two is seq 1 whole plus every piece of seq 2.
    let got = store.tail_page("trace/m1", 0, 2, 512, 1 << 20).unwrap();
    assert_eq!(got[0].seq, 1);
    assert_eq!(got[0].body.as_ref().unwrap()["text"], "before");
    let pieces: Vec<Frame> = got.into_iter().filter(|f| f.seq == 2).collect();
    assert_eq!(pieces.len(), n as usize);
}

/// Like `frame`, but with a caller-chosen body: `split_record`'s tests need
/// bodies whose serialized size is deliberately larger than one frame, which
/// `frame`'s fixed `{"text": ...}` shape around a plain string does not by
/// itself make convenient to construct in bulk.
fn split_test_frame(body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "trace/x-01".into(),
        model_id: Some("x-01".into()),
        seq: 42,
        ts: 1,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn a_record_that_fits_is_not_split() {
    let f = split_test_frame(serde_json::json!({"text": "small"}));
    let out = split_record(&f, MAX_DELIVER_BYTES);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].part, None);
    assert_eq!(out[0].parts, None);
    assert_eq!(out[0].body, f.body);
}

#[test]
fn a_split_record_rejoins_to_exactly_what_it_was() {
    let big = "x".repeat(300_000);
    let f = split_test_frame(serde_json::json!({"text": big}));
    let pieces = split_record(&f, 8 * 1024);
    assert!(
        pieces.len() > 30,
        "expected many pieces, got {}",
        pieces.len()
    );
    for (i, p) in pieces.iter().enumerate() {
        assert_eq!(
            p.seq, f.seq,
            "every piece carries the record's own sequence"
        );
        assert_eq!(p.part, Some(i as u32));
        assert_eq!(p.parts, Some(pieces.len() as u32));
        let size = serde_json::to_string(p).unwrap().len();
        assert!(size <= 8 * 1024, "piece {i} is {size} bytes");
    }
    assert_eq!(joined_body(&pieces), f.body);
}

#[test]
fn a_split_never_cuts_a_character_in_half() {
    // A body of multi-byte characters, split small enough that a naive byte
    // slice would land inside one. Each piece must be valid text on its own,
    // or the phone cannot parse what it assembles.
    let f = split_test_frame(serde_json::json!({"text": "é".repeat(20_000)}));
    let pieces = split_record(&f, 4 * 1024);
    for p in &pieces {
        let body = p.body.as_ref().expect("a piece carries a body");
        assert!(body.get("chunk").and_then(|c| c.as_str()).is_some());
    }
    assert_eq!(joined_body(&pieces), f.body);
}

#[test]
fn appending_past_the_cap_evicts_from_the_front_to_half_and_keeps_sequence_continuity() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), 10_000).unwrap();
    for i in 0..400 {
        store
            .append(frame("trace/x", &format!("record-{i:04}")))
            .unwrap();
    }

    // Eviction runs on its own thread, a moment after the append that queued
    // it; `close` finishes every queued job and joins.
    store.close();
    let bytes = store.disk_bytes("trace/x");
    assert!(
        bytes <= 10_000,
        "the channel did not come down to its cap: {bytes}"
    );
    // Half, not the line itself: evicting to the cap would mean every append
    // past it rewrites the whole file. What is left has to look like a channel
    // with room to grow, not like one scraped empty.
    assert!(bytes >= 4_000, "evicted far below half: {bytes}");

    let (lo, hi) = store.seq_bounds("trace/x").unwrap().unwrap();
    assert_eq!(hi, 400, "the newest record is not the one that was written");
    assert!(lo > 1, "nothing was evicted");

    // The sequence is the phone's only handle on where it is in a
    // conversation. Records leaving the front of the file must not renumber
    // what comes after them, or every gap marker the phone holds names a span
    // that no longer means what it did.
    let next = store.append(frame("trace/x", "after")).unwrap();
    assert_eq!(next.seq, 401, "eviction must not disturb the sequence");
    assert_eq!(
        store.range("trace/x", 401, 402).unwrap().len(),
        1,
        "the record written after an eviction is not readable"
    );
}

#[test]
fn the_control_channel_is_capped_too() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), 10_000).unwrap();
    for i in 0..400 {
        store
            .append(frame("control", &format!("record-{i:04}")))
            .unwrap();
    }

    // Activity maps, cards and listings all land here. Capping only
    // `trace/<model_id>` would leave one unbounded file behind a bounded one,
    // which is the same defect with a different filename.
    // Eviction runs on its own thread, a moment after the append that queued
    // it; `close` finishes every queued job and joins.
    store.close();
    assert!(
        store.disk_bytes("control") <= 10_000,
        "the control channel is over its cap"
    );
    let (lo, hi) = store.seq_bounds("control").unwrap().unwrap();
    assert_eq!(hi, 400);
    assert!(lo > 1, "the control channel was not evicted");
}

#[test]
fn eviction_never_drops_the_record_just_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), 10_000).unwrap();
    let bulk = "x".repeat(9_000);

    store.append(frame("control", &bulk)).unwrap();
    let second = store
        .append(frame("control", &format!("{bulk}-second")))
        .unwrap();

    // Two records of nine kilobytes each, a cap of ten and a floor of five:
    // the arithmetic says drop both. A store that silently discards the record
    // it was just handed is worse than one briefly over its ceiling, and the
    // next append brings it down anyway — so the newest is kept whatever the
    // arithmetic says.
    store.close();
    let held = store.range("control", 0, u64::MAX).unwrap();
    assert_eq!(
        held.len(),
        1,
        "both records were kept, or both were dropped"
    );
    assert_eq!(
        held[0].seq, second.seq,
        "the record just written was evicted"
    );
    assert_eq!(
        held[0].body.as_ref().unwrap()["text"],
        format!("{bulk}-second"),
    );
}

/// Writes a channel file directly, without a store, so a test can start from a
/// channel that is already over a ceiling nothing has ever applied to it —
/// which is what lowering `trace_cap_bytes` and restarting leaves behind.
///
/// The size is the fixture's own and fixed: what is under test is a ceiling,
/// so a fixture that grew until something stopped it would be measuring the
/// feature with itself.
fn seed_channel(dir: &std::path::Path, file: &str, bytes: u64) -> std::path::PathBuf {
    use std::io::Write as _;
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(file);
    let mut fh = std::fs::File::create(&path).unwrap();
    let mut written = 0u64;
    let mut seq = 1u64;
    while written < bytes {
        let mut f = frame("control", &format!("seeded-{seq:08}"));
        f.seq = seq;
        let line = serde_json::to_string(&f).unwrap();
        writeln!(fh, "{line}").unwrap();
        written += line.len() as u64 + 1;
        seq += 1;
    }
    path
}

fn size_of(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Lowering the cap and reopening is the case this serves: without a prune, a
/// channel only ever comes down when it is next appended to, and for a
/// resident that has been stopped that is never.
///
/// Asserted after `close` rather than by polling, which is what makes this two
/// tests in one: the eviction runs on its own thread, so a file at its floor
/// the instant `close` returns is also proof that `close` waited for the queue
/// rather than merely asking it to stop.
#[test]
fn a_channel_already_over_the_cap_is_pruned_when_the_daemon_asks() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed_channel(dir.path(), "control.jsonl", 40_000);
    let before = size_of(&path);

    let store = TraceStore::open(dir.path(), 20_000).unwrap();
    assert_eq!(
        size_of(&path),
        before,
        "opening the store pruned on its own — every one-shot CLI command opens one too, \
         and a rewrite from one of those races the daemon's appends"
    );

    store.prune_oversized().unwrap();
    store.close();
    let after = size_of(&path);
    assert!(
        after <= 10_000,
        "the channel was still {after} bytes after a prune to a floor of 10,000"
    );
    assert!(after > 0, "the channel was emptied rather than evicted");

    // Nothing was written, so what survives is the newest of what was there.
    let held = store.range("control", 0, u64::MAX).unwrap();
    let (_, hi) = store.seq_bounds("control").unwrap().unwrap();
    assert_eq!(
        held.last().unwrap().seq,
        hi,
        "the newest seeded record did not survive the prune"
    );
}

/// The eviction thread rewrites whatever file it is handed, so what it is
/// handed has to be a channel. `file_for` percent-encodes a channel name and
/// nothing decodes it, so the prune finds its work by listing the directory —
/// where the nonce log, a launcher's prompt file and a half-written temporary
/// all live too.
#[test]
fn a_prune_leaves_files_that_are_not_channels_alone() {
    let dir = tempfile::tempdir().unwrap();
    let nonces = dir.path().join("nonces.log");
    std::fs::write(&nonces, "n".repeat(40_000)).unwrap();
    let tmp = dir.path().join("control.jsonl.4242.beef.tmp");
    std::fs::write(&tmp, "t".repeat(40_000)).unwrap();

    let store = TraceStore::open(dir.path(), 20_000).unwrap();
    store.prune_oversized().unwrap();
    store.close();

    assert_eq!(size_of(&nonces), 40_000, "the nonce log was rewritten");
    assert_eq!(size_of(&tmp), 40_000, "a temporary file was rewritten");
}

/// An uncapped store has no eviction thread at all, so there is nothing to
/// queue to and nothing to wait for. Both calls have to be answers rather than
/// panics: `Cp::new` makes them whatever the config says.
#[test]
fn pruning_and_closing_an_uncapped_store_are_both_no_ops() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed_channel(dir.path(), "control.jsonl", 40_000);
    let before = size_of(&path);
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    store.prune_oversized().unwrap();
    store.close();
    assert_eq!(size_of(&path), before);
}

/// Nothing drops the store at shutdown — every daemon thread holds an `Arc`
/// clone of the control plane — so `close` runs while other threads may still
/// be appending, and it may be reached more than once.
#[test]
fn a_second_close_is_a_no_op_and_appending_after_one_still_records() {
    let dir = tempfile::tempdir().unwrap();
    // A cap one record cannot fit under, so the first append queues an
    // eviction and the close below has something to drain — and the second
    // append is a send to a thread that has already returned.
    let store = TraceStore::open(dir.path(), 100).unwrap();
    store.append(frame("control", "before")).unwrap();
    store.close();
    store.close();

    let after = store.append(frame("control", "after")).unwrap();
    assert_eq!(after.seq, 2, "an append after a close lost its record");
    assert_eq!(
        store.range("control", 2, 3).unwrap().len(),
        1,
        "the record written after a close is not readable"
    );
}

/// What one history page costs on a channel of a given size — the measurement
/// the shipped cap was chosen from, kept so the choice can be re-made on
/// another machine rather than argued about.
///
/// A measurement, not a check: it asserts nothing, it writes up to 256 MiB,
/// and it is `#[ignore]`d so no gate ever runs it. Run it deliberately, and
/// run it under a ceiling of its own — a fixture that consumes a resource
/// bounds itself rather than trusting the thing it is measuring:
///
/// ```text
/// cargo test -p tunel-cp --test store --no-run
/// ( ulimit -v 4194304
///   ./target/debug/deps/store-<hash> --ignored --nocapture --test-threads=1 \
///       range_page_cost_by_channel_size )
/// ```
///
/// `ulimit -v` is applied by the kernel whatever the process then does, so a
/// read that needs more than four gigabytes fails the test instead of taking
/// the machine's login slice down with it.
///
/// What it measures and why that is the cost that matters: `range` reads a
/// channel's **whole file** and parses every line of it, and `range_page`,
/// `tail_page` and `seq_bounds` are each a filter over one `range`. So a phone
/// asking for one page of a hundred records pays for the whole channel, and
/// `seq_bounds` — which every tail reply calls — is literally
/// `range(channel, 0, u64::MAX)`.
#[test]
#[ignore = "a measurement, not a check: writes up to 256 MiB and takes minutes"]
fn range_page_cost_by_channel_size() {
    use std::io::Write as _;

    for mib in [64u64, 128, 256] {
        let dir = tempfile::tempdir().unwrap();
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        let channel = "trace/bench";
        let path = store.channel_path(channel);

        // Streamed one record at a time. Building the file as a `String` and
        // writing it once would make the fixture itself the largest thing on
        // the machine, which is the mistake this project has already paid a
        // machine-wide outage for.
        let target = mib * 1024 * 1024;
        let body = "y".repeat(480);
        let mut records = 0u64;
        {
            let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            let mut written = 0u64;
            while written < target {
                records += 1;
                let mut f = frame(channel, &body);
                f.seq = records;
                let line = serde_json::to_string(&f).unwrap();
                writeln!(out, "{line}").unwrap();
                written += line.len() as u64 + 1;
            }
            out.flush().unwrap();
        }

        let started = std::time::Instant::now();
        let page = store
            .range_page(channel, 0, u64::MAX, 0, 512, 48 * 1024)
            .unwrap();
        let range_page = started.elapsed();

        let started = std::time::Instant::now();
        let bounds = store.seq_bounds(channel).unwrap();
        let seq_bounds = started.elapsed();

        println!(
            "{mib} MiB: {records} records, {} bytes on disk — range_page {range_page:?} \
             ({} frames back), seq_bounds {seq_bounds:?} {bounds:?}",
            store.disk_bytes(channel),
            page.len(),
        );

        // The file goes before the next size is built. Two of these at once is
        // hundreds of megabytes of scratch for no reason, and the point of
        // measuring three sizes is three separate measurements.
        drop(store);
        dir.close().unwrap();
    }
}

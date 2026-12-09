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

/// The helper creates timestamp-distinct records where tests need channel
/// presence without a particular body.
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
    // Preserve sequence continuity across reopen so scrollback cursors stay valid.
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
    // Replacing slashes with underscores would map both names to one file.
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

    // Seed a partial JSON line directly to model an interrupted store write
    // without its trailing newline.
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

/// Frame count alone cannot bound a history response because record sizes
/// vary. Exceeding the phone link's message limit disconnects the session
/// and prevents the requested gap from loading.
#[test]
fn a_history_page_stays_under_the_byte_budget_and_the_pages_cover_the_range() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    // Choose a budget that fits several records but requires several pages.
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
    // Missing or repeated sequences would corrupt the app's reconstructed
    // scrollback, so require complete coverage exactly once.
    assert_eq!(seen, (1..=40).collect::<Vec<u64>>());
}

/// Split records above `MAX_DELIVER_BYTES` at a shared sequence, reserving
/// the oversize marker for `MAX_CHUNKED_BYTES`. Resume pagination within a
/// record using `from_part` so no unfetched pieces are skipped.
/// Keep the page budget far below a piece's size: the split ceiling must be
/// independent of requested page size so history and live delivery use the
/// same piece boundaries.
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

    let small = collected
        .iter()
        .find(|f| f.seq == 2)
        .expect("the walk carries on past the split record");
    assert_eq!(small.body.as_ref().unwrap()["text"], "small");
}

/// The store applies `from_part` only to the record at `from_seq`. If that
/// sequence is absent, skipping pieces of the next record would lose text
/// without creating a detectable sequence gap.
#[test]
fn from_part_is_not_applied_to_a_record_other_than_from_seq() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();

    // Bypass append sequencing to leave the requested sequence absent
    // while retaining a later split record on disk.
    let big = "x".repeat(MAX_DELIVER_BYTES + 20_000);
    let mut f = frame("trace/m1", &big);
    f.seq = 5;
    let path = store.channel_path("trace/m1");
    std::fs::write(&path, format!("{}\n", serde_json::to_string(&f).unwrap())).unwrap();

    // The requested part belongs to absent sequence 1, so sequence 5
    // must start with its own part zero.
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

    // Return `None` for absent or wholly unparseable channels. Returning
    // sequence zero would imply a stored range the caller could request.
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

    // Seed a non-one floor directly to catch a constant lower bound.
    // Otherwise the phone could request missing records that can never load.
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

    // An exclusive `after_seq` prevents redelivery of the last held record.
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
    assert!(store
        .tail_page("trace/never", 0, 100, 512, 1 << 20)
        .unwrap()
        .is_empty());
}

/// Tail limits count records rather than frames. A split record shares
/// one sequence across frames, and cutting its pieces at the tail boundary
/// would prevent reassembly and leave its output blank.
#[test]
fn a_tail_never_splits_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    let big = "x".repeat(MAX_DELIVER_BYTES + 20_000);
    store.append(frame("trace/m1", "before")).unwrap();
    store.append(frame("trace/m1", &big)).unwrap();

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

    let got = store.tail_page("trace/m1", 0, 2, 512, 1 << 20).unwrap();
    assert_eq!(got[0].seq, 1);
    assert_eq!(got[0].body.as_ref().unwrap()["text"], "before");
    let pieces: Vec<Frame> = got.into_iter().filter(|f| f.seq == 2).collect();
    assert_eq!(pieces.len(), n as usize);
}

/// The helper allows arbitrary JSON bodies for bulk split cases, beyond the
/// fixed text wrapper used by the other helper.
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
    // Use multibyte text to detect byte splits inside a UTF-8 character.
    // Each chunk must remain valid text for reassembly by the app.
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

    // Eviction runs on another thread. Close drains queued jobs and joins it.
    store.close();
    let bytes = store.disk_bytes("trace/x");
    assert!(
        bytes <= 10_000,
        "the channel did not come down to its cap: {bytes}"
    );
    // Evict toward half the cap to leave append capacity. Evicting only
    // to the cap would rewrite the file again after almost every append.
    assert!(bytes >= 4_000, "evicted far below half: {bytes}");

    let (lo, hi) = store.seq_bounds("trace/x").unwrap().unwrap();
    assert_eq!(hi, 400, "the newest record is not the one that was written");
    assert!(lo > 1, "nothing was evicted");

    // Preserve sequences when discarding old records so the app's existing
    // gap cursors continue to identify the same conversation positions.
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

    // Cap `control` too because activity maps, cards and listings could
    // otherwise grow without bound. Close waits for the eviction worker.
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

    // Neither record fits below the half-cap floor. Preserve the newest
    // instead of emptying the channel, even if that leaves it above the floor.
    // A later append can evict it once it is no longer newest.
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

/// Seed directly to model a channel already over a newly lowered cap.
/// Bound fixture size independently of eviction so a broken cap cannot
/// cause unbounded writes.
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

/// Explicit pruning must reclaim inactive channels after a cap reduction.
/// Assert after close to verify it waits for the queued eviction as well
/// as verifying pruning itself.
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

    let held = store.range("control", 0, u64::MAX).unwrap();
    let (_, hi) = store.seq_bounds("control").unwrap().unwrap();
    assert_eq!(
        held.last().unwrap().seq,
        hi,
        "the newest seeded record did not survive the prune"
    );
}

/// Channel names are percent-encoded by `file_for`, with no decoder, so
/// pruning filters a directory listing for filenames the encoder could produce.
/// Nonce logs and incomplete rename files must never reach the eviction worker.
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

/// An uncapped store has no eviction worker. Prune and close must remain
/// safe because daemon startup and shutdown call them for every cap setting.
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

/// Other threads retain `Arc<Cp>` at shutdown, so explicit close must
/// tolerate concurrent appends and repeated calls.
#[test]
fn a_second_close_is_a_no_op_and_appending_after_one_still_records() {
    let dir = tempfile::tempdir().unwrap();
    // Use a cap below one record so close drains an eviction. The second
    // append then exercises a store whose eviction worker has exited.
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

/// Every kind of read a phone can make of `channel`, through `store`, which
/// may answer from its offset index, and through a store opened afresh on the
/// same directory for each read, whose first read is always a full scan. The
/// answers are compared as serialized JSON, so they must be byte-identical.
fn assert_reads_agree(store: &TraceStore, dir: &std::path::Path, channel: &str) {
    let fresh = || TraceStore::open(dir, u64::MAX).unwrap();
    let json = |frames: Vec<Frame>| serde_json::to_string(&frames).unwrap();
    let bounds = fresh().seq_bounds(channel).unwrap();
    assert_eq!(store.seq_bounds(channel).unwrap(), bounds, "seq_bounds");
    let (lo, hi) = bounds.unwrap_or((0, 0));
    let mut seqs = vec![0, 1, lo, lo + 1, (lo + hi) / 2, hi, hi + 1, u64::MAX];
    seqs.sort_unstable();
    seqs.dedup();
    for &from in &seqs {
        for &to in &seqs {
            assert_eq!(
                json(store.range(channel, from, to).unwrap()),
                json(fresh().range(channel, from, to).unwrap()),
                "range {from}..{to}"
            );
        }
    }
    let limits = [(1, 1 << 20), (3, 4096), (512, 48 * 1024)];
    for &from in &seqs {
        for part in [0, 1, 3] {
            for (frames, bytes) in limits {
                assert_eq!(
                    json(
                        store
                            .range_page(channel, from, u64::MAX, part, frames, bytes)
                            .unwrap()
                    ),
                    json(
                        fresh()
                            .range_page(channel, from, u64::MAX, part, frames, bytes)
                            .unwrap()
                    ),
                    "range_page from {from} part {part} limits {frames}/{bytes}"
                );
            }
        }
    }
    for &after in &seqs {
        for tail in [1, 2, 5, 1000] {
            for (frames, bytes) in limits {
                assert_eq!(
                    json(
                        store
                            .tail_page(channel, after, tail, frames, bytes)
                            .unwrap()
                    ),
                    json(
                        fresh()
                            .tail_page(channel, after, tail, frames, bytes)
                            .unwrap()
                    ),
                    "tail_page after {after} tail {tail} limits {frames}/{bytes}"
                );
            }
        }
    }
}

/// A record cut into several pieces on delivery, so the reads under test
/// cross records that page boundaries split.
fn multipart_frame(channel: &str, n: usize) -> Frame {
    let f = frame(channel, &format!("{n}-{}", "z".repeat(70_000)));
    assert!(split_record(&f, MAX_DELIVER_BYTES).len() > 1);
    f
}

#[test]
fn a_read_through_the_index_matches_a_full_scan_as_the_channel_grows() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 0..30 {
        if i == 4 {
            store.append(multipart_frame("trace/m1", i)).unwrap();
        } else {
            store.append(frame("trace/m1", &format!("r{i}"))).unwrap();
        }
        store
            .append(frame("trace/m2", &format!("other-{i}")))
            .unwrap();
    }

    store
        .range_page("trace/m1", 1, u64::MAX, 0, 5, 4096)
        .unwrap();
    let scans = store.full_scans();
    assert_reads_agree(&store, dir.path(), "trace/m1");
    assert_eq!(
        store.full_scans(),
        scans,
        "a read after the first parsed the whole file again"
    );

    for i in 30..40 {
        if i == 36 {
            store.append(multipart_frame("trace/m1", i)).unwrap();
        } else {
            store.append(frame("trace/m1", &format!("r{i}"))).unwrap();
        }
    }
    assert_reads_agree(&store, dir.path(), "trace/m1");
    assert_eq!(
        store.full_scans(),
        scans,
        "an append dropped the index instead of extending it"
    );
}

/// The store's file can hold lines that are not this channel's records: a line
/// of another channel (which `file_for` makes impossible, and the reads refuse
/// anyway), an unparseable line, and a last line a killed writer left without
/// its newline. An index read spans such lines and must skip them as a scan
/// does.
#[test]
fn foreign_and_torn_lines_are_skipped_through_the_index_as_by_a_scan() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        store.channel_path("trace/m1")
    };
    {
        let mut fh = std::fs::File::create(&path).unwrap();
        for seq in 1..=6u64 {
            let mut f = frame("trace/m1", &format!("own-{seq}"));
            f.seq = seq;
            writeln!(fh, "{}", serde_json::to_string(&f).unwrap()).unwrap();
            if seq == 3 {
                let mut foreign = frame("trace/other", "not this channel's");
                foreign.seq = 4;
                writeln!(fh, "{}", serde_json::to_string(&foreign).unwrap()).unwrap();
                writeln!(fh, "not a frame").unwrap();
            }
        }
        let mut torn = frame("trace/m1", "cut off");
        torn.seq = 7;
        let line = serde_json::to_string(&torn).unwrap();
        write!(fh, "{}", &line[..line.len() / 2]).unwrap();
    }

    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    store.seq_bounds("trace/m1").unwrap();
    let scans = store.full_scans();
    assert_reads_agree(&store, dir.path(), "trace/m1");
    assert_eq!(store.full_scans(), scans, "the index was not used");
    assert_eq!(
        store.range("trace/m1", 4, 5).unwrap()[0]
            .body
            .as_ref()
            .unwrap()["text"],
        "own-4",
        "a frame of another channel was returned at this channel's sequence"
    );

    // The first append in this process ends the torn line, which changes the
    // file under the index.
    store.append(frame("trace/m1", "after the tear")).unwrap();
    assert_reads_agree(&store, dir.path(), "trace/m1");
}

#[test]
fn the_index_follows_an_eviction_from_the_front() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), 10_000).unwrap();
    for i in 0..60 {
        store
            .append(frame("trace/x", &format!("record-{i:04}")))
            .unwrap();
    }
    store
        .range_page("trace/x", 1, u64::MAX, 0, 5, 4096)
        .unwrap();
    for i in 60..400 {
        store
            .append(frame("trace/x", &format!("record-{i:04}")))
            .unwrap();
    }
    store.close();
    assert!(
        store.seq_bounds("trace/x").unwrap().unwrap().0 > 1,
        "nothing was evicted"
    );
    assert_reads_agree(&store, dir.path(), "trace/x");
}

#[test]
fn the_index_follows_a_prune_of_an_oversized_channel() {
    let dir = tempfile::tempdir().unwrap();
    seed_channel(dir.path(), "control.jsonl", 40_000);
    let store = TraceStore::open(dir.path(), 20_000).unwrap();
    store
        .range_page("control", 1, u64::MAX, 0, 5, 4096)
        .unwrap();
    store.prune_oversized().unwrap();
    store.close();
    assert!(
        store.seq_bounds("control").unwrap().unwrap().0 > 1,
        "nothing was pruned"
    );
    assert_reads_agree(&store, dir.path(), "control");
}

#[test]
fn the_index_follows_a_removed_and_recreated_channel() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 0..10 {
        store
            .append(frame("trace/m1", &format!("first-{i}")))
            .unwrap();
    }
    store
        .range_page("trace/m1", 1, u64::MAX, 0, 5, 4096)
        .unwrap();
    store.remove_channel("trace/m1").unwrap();
    assert_eq!(store.seq_bounds("trace/m1").unwrap(), None);
    for i in 0..4 {
        store
            .append(frame("trace/m1", &format!("second-{i}")))
            .unwrap();
    }
    assert_reads_agree(&store, dir.path(), "trace/m1");
}

/// A scan reads the file without the channel lock, so this daemon can append
/// while it runs. The index the scan installs must still hold those records,
/// or every later read through it would miss them.
#[test]
fn records_appended_while_a_scan_reads_are_in_the_index_it_installs() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 0..5 {
        store
            .append(frame("trace/m1", &format!("before-{i}")))
            .unwrap();
    }
    let fired = std::sync::atomic::AtomicBool::new(false);
    store.after_scan_read_for_test(move |store| {
        if !fired.swap(true, std::sync::atomic::Ordering::Relaxed) {
            store.append(frame("trace/m1", "during-0")).unwrap();
            store.append(frame("trace/m1", "during-1")).unwrap();
        }
    });

    assert_eq!(
        store.seq_bounds("trace/m1").unwrap(),
        Some((1, 5)),
        "the scan answers from what it read"
    );
    let scans = store.full_scans();
    assert_eq!(store.seq_bounds("trace/m1").unwrap(), Some((1, 7)));
    assert_eq!(store.full_scans(), scans, "the index was not installed");
    store.append(frame("trace/m1", "after")).unwrap();
    assert_reads_agree(&store, dir.path(), "trace/m1");
    assert_eq!(store.full_scans(), scans, "the index was dropped");
}

/// A one-shot `tunel-cp` command opens its own store on the same directory,
/// and its appends never pass through this store's index.
#[test]
fn an_append_from_another_store_on_the_directory_is_not_missed() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
    for i in 0..10 {
        store
            .append(frame("trace/m1", &format!("here-{i}")))
            .unwrap();
    }
    store.seq_bounds("trace/m1").unwrap();

    let other = TraceStore::open(dir.path(), u64::MAX).unwrap();
    other.append(frame("trace/m1", "from elsewhere")).unwrap();
    assert_eq!(store.seq_bounds("trace/m1").unwrap(), Some((1, 11)));
    assert_reads_agree(&store, dir.path(), "trace/m1");
}

/// The benchmark measures history cost by channel size to support choosing a
/// trace cap on another machine. This ignored benchmark asserts nothing and
/// writes up to 256 MiB. Run it deliberately with an independent address-space
/// bound:
///
/// ```text
/// cargo test --release -p tunel-cp --test store --no-run
/// ( ulimit -v 4194304
///   ./target/release/deps/store-<hash> --ignored --nocapture --test-threads=1 \
///       range_page_cost_by_channel_size )
/// ```
///
/// The kernel enforces the four-gigabyte address-space bound even if the
/// reader allocates too much, protecting the machine's login slice.
/// The first read of a channel parses the entire file and builds the store's
/// offset index (`first page`). Later reads seek through the index: a page
/// from a third of the way in (`next page`), one from the middle of the
/// channel (`range_page`), `seq_bounds`, which every tail reply also calls,
/// and a tail. The two pages are timed separately because the read right
/// after a scan has measured slower than every later one, and slower the
/// larger the scan was.
#[test]
#[ignore = "a measurement, not a check: writes up to 256 MiB and takes minutes"]
fn range_page_cost_by_channel_size() {
    use std::io::Write as _;

    for mib in [64u64, 128, 256] {
        let dir = tempfile::tempdir().unwrap();
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        let channel = "trace/bench";
        let path = store.channel_path(channel);

        // Stream records to avoid a whole-channel `String` alongside the reader's
        // allocation. A resource fixture without its own allocation bound has
        // caused a machine-wide outage.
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
        let first_page = started.elapsed();

        let started = std::time::Instant::now();
        store
            .range_page(channel, records / 3, u64::MAX, 0, 512, 48 * 1024)
            .unwrap();
        let next_page = started.elapsed();

        let started = std::time::Instant::now();
        let middle = store
            .range_page(channel, records / 2, u64::MAX, 0, 512, 48 * 1024)
            .unwrap();
        let range_page = started.elapsed();

        let started = std::time::Instant::now();
        let bounds = store.seq_bounds(channel).unwrap();
        let seq_bounds = started.elapsed();

        let started = std::time::Instant::now();
        let tail = store.tail_page(channel, 0, 100, 512, 48 * 1024).unwrap();
        let tail_page = started.elapsed();

        println!(
            "{mib} MiB: {records} records, {} bytes on disk — first page {first_page:?} \
             ({} frames back), next page {next_page:?}, range_page {range_page:?} ({} frames back), \
             seq_bounds {seq_bounds:?} {bounds:?}, tail_page {tail_page:?} ({} frames back)",
            store.disk_bytes(channel),
            page.len(),
            middle.len(),
            tail.len(),
        );

        // Release each file before seeding the next size to avoid holding
        // multiple large fixtures during separate measurements.
        drop(store);
        dir.close().unwrap();
    }
}

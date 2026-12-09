use super::*;

/// A transcript written by a real harness, recorded, with paths and account
/// details replaced.
///
/// The fixture is recorded, not hand-written, because it contains cases a
/// hand-written one would miss: `queue-operation`, `attachment`,
/// `file-history-snapshot`, `last-prompt`, `mode` and `permission-mode`
/// records, a synthetic placeholder closing a turn the model never answered,
/// and a final prompt left unanswered by a real SIGKILL. This module must
/// handle every one of them, and a fixture written from the code's own
/// assumptions would contain none.
const REAL: &str = include_str!("../../../tests/fixtures/terminal-transcript.jsonl");

// The recorded conversation with human-origin prompts for import tail tests.
const HUMAN: &str = include_str!("../../../tests/fixtures/terminal-transcript-human.jsonl");

fn fixture(dir: &Path) -> PathBuf {
    let path = dir.join("real.jsonl");
    std::fs::write(&path, HUMAN).unwrap();
    path
}

fn from_start(path: &Path) -> HeldPeriod {
    read_after(
        path,
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    )
    .expect("the fixture is readable")
}

fn text_of(rec: &HeldRecord) -> String {
    rec.message["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[test]
fn a_real_transcript_yields_only_what_was_said_in_the_order_it_was_said() {
    let dir = tempfile::tempdir().unwrap();
    let held = from_start(&fixture(dir.path()));

    let said: Vec<(bool, String)> = held
        .records
        .iter()
        .map(|r| (r.typed, text_of(r).lines().next().unwrap_or("").to_string()))
        .collect();
    assert_eq!(
        said,
        vec![
            (true, "Reply with exactly the word: SIX".to_string()),
            (false, String::new()),
            (false, "SIX".to_string()),
            (
                true,
                "Write out the numbers one to four hundred as English words, one per line, \
                 no other text."
                    .to_string()
            ),
            (true, "Reply with exactly the word: SEVEN".to_string()),
            (false, String::new()),
            (false, "SEVEN".to_string()),
            (
                true,
                "Write out the numbers one to four hundred as English words, one per line."
                    .to_string()
            ),
        ],
        "the translation did not produce the conversation the transcript holds"
    );
    assert_eq!(
        held.unreadable_lines, 0,
        "a line of the real transcript would not parse"
    );
}

/// A resuming harness writes `No response requested.` to close a turn whose
/// answer was never persisted, and that placeholder carries
/// `isApiErrorMessage: false`. A filter on the flag alone lets it through,
/// and the unanswered turn reaches the phone looking answered.
#[test]
fn the_synthetic_placeholder_that_closes_an_unanswered_turn_is_not_carried() {
    let dir = tempfile::tempdir().unwrap();
    let held = from_start(&fixture(dir.path()));
    assert!(
        !held
            .records
            .iter()
            .any(|r| text_of(r).contains("No response requested")),
        "a placeholder the harness wrote about itself was carried across as \
         something the model said"
    );
}

/// The fixture's session was killed during a reply, so its last prompt has
/// no answer. The inline tail is the last *complete* exchange followed by
/// that prompt, marked, not the prompt alone and not the exchange with the
/// prompt hidden.
#[test]
fn a_period_ending_in_an_unanswered_prompt_shows_the_exchange_before_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let held = from_start(&fixture(dir.path()));

    let dangling = held.unanswered.expect("the last prompt was never answered");
    assert_eq!(
        dangling,
        held.records.len() - 1,
        "the dangling message is not the last record"
    );
    let tail: Vec<String> = held.records[held.tail_from..]
        .iter()
        .map(|r| text_of(r).lines().next().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        tail,
        vec![
            "Reply with exactly the word: SEVEN".to_string(),
            String::new(),
            "SEVEN".to_string(),
            "Write out the numbers one to four hundred as English words, one per line.".to_string(),
        ],
        "the inline tail is not the last complete exchange plus the unanswered message"
    );
}

/// The ordinary case, which the fixture cannot show because its session was
/// killed: a period whose last exchange has a reply shows that exchange and
/// nothing before it.
#[test]
fn a_period_ending_in_an_answered_exchange_shows_only_that_exchange() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("answered.jsonl");
    let mut text = HUMAN.to_string();
    text.push_str(
        &serde_json::json!({
            "type": "assistant",
            "uuid": "d1e4c37a-0000-4000-8000-00000000beef",
            "timestamp": "2026-08-14T13:25:00.000Z",
            "message": { "role": "assistant", "content": [{"type": "text", "text": "One"}] },
        })
        .to_string(),
    );
    text.push('\n');
    std::fs::write(&path, text).unwrap();

    let held = from_start(&path);
    assert!(
        held.unanswered.is_none(),
        "a reply arrived and the period is still reported as dangling"
    );
    let tail: Vec<String> = held.records[held.tail_from..]
        .iter()
        .map(|r| text_of(r).lines().next().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        tail,
        vec![
            "Write out the numbers one to four hundred as English words, one per line.".to_string(),
            "One".to_string(),
        ],
        "the tail is not the last exchange"
    );
}

/// Records out of order in the file come out in time order. Records written
/// by concurrent processes interleave, and keeping file order would put a
/// reply before the prompt it answers.
#[test]
fn records_are_ordered_by_their_own_timestamps_and_not_by_file_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out-of-order.jsonl");
    let line = |uuid: &str, ts: &str, text: &str| {
        serde_json::json!({
            "type": "assistant",
            "uuid": uuid,
            "timestamp": ts,
            "message": { "role": "assistant", "content": [{"type": "text", "text": text}] },
        })
        .to_string()
    };
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n",
            line("u-2", "2026-08-14T13:00:02.000Z", "second"),
            line("u-3", "2026-08-14T13:00:03.000Z", "third"),
            line("u-1", "2026-08-14T13:00:01.000Z", "first"),
        ),
    )
    .unwrap();

    let held = from_start(&path);
    let said: Vec<String> = held.records.iter().map(text_of).collect();
    assert_eq!(said, vec!["first", "second", "third"]);
}

/// The cursor makes a second pick-up import nothing. Both parts are needed:
/// the timestamp bound, and the uuid that excludes the already imported
/// record at the cursor's own millisecond.
#[test]
fn a_cursor_excludes_the_record_it_names_and_everything_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let all = from_start(&path);
    let cut = &all.records[all.records.len() - 2];

    let rest = read_after(
        &path,
        &Since {
            after_ms: cut.at,
            skip: vec![cut.uuid.clone()],
        },
    )
    .unwrap();
    let said: Vec<String> = rest
        .records
        .iter()
        .map(|r| text_of(r).lines().next().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        said,
        vec![
            "Write out the numbers one to four hundred as English words, one per line.".to_string()
        ],
        "the cursor did not exclude itself and everything before it"
    );

    let last = all.records.last().unwrap();
    let nothing = read_after(
        &path,
        &Since {
            after_ms: last.at,
            skip: vec![last.uuid.clone()],
        },
    )
    .unwrap();
    assert!(
        nothing.records.is_empty(),
        "a cursor at the end of the transcript still found records to import"
    );
}

/// Two records share a millisecond, an import stopped between them, and the
/// second must still be imported.
///
/// A per-record cursor produces this case: the store refuses a write, or the
/// importing process dies, and the cursor names the first of two records
/// sharing a millisecond. A bound that excluded that millisecond left the
/// second record permanently below it, neither duplicated nor reported. The
/// millisecond is therefore not excluded, and the records imported from it
/// are listed by id.
#[test]
fn a_sibling_sharing_the_cursors_millisecond_is_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("same-ms.jsonl");
    let line = |uuid: &str, ts: &str, text: &str| {
        serde_json::json!({
            "type": "assistant",
            "uuid": uuid,
            "timestamp": ts,
            "message": { "role": "assistant", "content": [{"type": "text", "text": text}] },
        })
        .to_string()
    };
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n",
            line("u-1", "2026-08-14T13:00:01.500Z", "carried"),
            line("u-2", "2026-08-14T13:00:01.500Z", "its sibling"),
            line("u-3", "2026-08-14T13:00:02.000Z", "after them both"),
        ),
    )
    .unwrap();

    let all = from_start(&path);
    let carried = &all.records[0];
    let rest = read_after(
        &path,
        &Since {
            after_ms: carried.at,
            skip: vec![carried.uuid.clone()],
        },
    )
    .unwrap();
    let said: Vec<String> = rest.records.iter().map(text_of).collect();
    assert_eq!(
        said,
        vec!["its sibling", "after them both"],
        "a record sharing the cursor's millisecond was excluded from every \
         future import rather than carried across"
    );

    // Once both records are in the cursor, neither is imported again, so the
    // non-excluded millisecond does not produce a duplicate on every later
    // pick-up.
    let after_both = read_after(
        &path,
        &Since {
            after_ms: carried.at,
            skip: vec![carried.uuid.clone(), all.records[1].uuid.clone()],
        },
    )
    .unwrap();
    assert_eq!(
        after_both
            .records
            .iter()
            .map(text_of)
            .collect::<Vec<String>>(),
        vec!["after them both"],
        "a record already carried across its own millisecond was imported again"
    );
}

/// A line another program wrote only partly is normal, and must not fail the
/// whole period. The count of such lines is kept, because a partly read
/// transcript must be reported as such.
#[test]
fn an_unparseable_line_is_counted_rather_than_failing_the_import() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn.jsonl");
    std::fs::write(
        &path,
        format!(
            "{}\n{{\"type\":\"assist\n",
            serde_json::json!({
                "type": "assistant",
                "uuid": "u-1",
                "timestamp": "2026-08-14T13:00:01.000Z",
                "message": { "role": "assistant", "content": [{"type": "text", "text": "kept"}] },
            })
        ),
    )
    .unwrap();

    let held = from_start(&path);
    assert_eq!(held.records.len(), 1);
    assert_eq!(
        held.unreadable_lines, 1,
        "the torn line was skipped without being counted, so nothing on the \
         wire would say the transcript was only partly read"
    );
    // The count is also written on the wire, on the boundary record that
    // opens the held period, because a partly read transcript is a weaker
    // record than one read in full.
    assert_eq!(
        boundary_body(1, held.unreadable_lines).get("unreadable_lines"),
        Some(&serde_json::json!(1))
    );
    assert_eq!(
        boundary_body(1, 0).get("unreadable_lines"),
        None,
        "a transcript read whole still claims lines it could not read"
    );
}

/// A transcript's `user` records are of two kinds. Text a person typed is
/// written as a plain string. A tool result, or a skill body the harness
/// wrote into its own conversation during a turn, is written as a block
/// array. Only the first kind starts an exchange. Treating the second as the
/// operator's text would cut the tail at the wrong record and report the
/// turn before it as unanswered.
#[test]
fn a_record_the_harness_fed_itself_does_not_begin_an_exchange() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fed.jsonl");
    std::fs::write(
        &path,
        [
            serde_json::json!({
                "type": "user",
                "uuid": "u-1",
                "timestamp": "2026-08-14T13:00:01.000Z",
                "message": { "role": "user", "content": "a question" },
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a-1",
                "timestamp": "2026-08-14T13:00:02.000Z",
                "message": { "role": "assistant", "content": [
                    { "type": "tool_use", "name": "Bash", "input": { "command": "ls" } }
                ] },
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "uuid": "u-2",
                "timestamp": "2026-08-14T13:00:03.000Z",
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "content": "a b c" }
                ] },
            })
            .to_string(),
        ]
        .join("\n"),
    )
    .unwrap();

    let held = from_start(&path);
    assert_eq!(
        held.records.iter().map(|r| r.typed).collect::<Vec<_>>(),
        vec![true, false, false],
        "a record the harness fed itself was read as something a person typed"
    );
    assert_eq!(
        held.unanswered, None,
        "an exchange the model answered with a tool call was reported as unanswered"
    );
    assert_eq!(
        held.tail_from, 0,
        "the tail was cut at a point nobody chose"
    );
    // Only the typed record carries the operator marker, the same field the
    // live chat path sets.
    let origins: Vec<Option<String>> = held
        .records
        .iter()
        .map(|r| {
            record_body(r, false)
                .get("tunel_origin")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        origins,
        vec![Some("operator".to_string()), None, None],
        "the wire does not say which of these the operator actually typed"
    );
}

#[test]
fn a_missing_transcript_is_a_reason_and_not_a_guess() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".claude/projects")).unwrap();
    let err = locate(dir.path(), Path::new("/nowhere"), "no-such-session")
        .expect_err("a session with no transcript was located anyway");
    assert!(
        err.text.contains("no-such-session"),
        "the note does not name the session it could not read: {}",
        err.text
    );
}

/// The derived path is a fast path, and the search finds the file when it
/// misses. A transcript has been observed to move between project
/// directories during a session, leaving nothing behind, so derivation
/// without the search would find nothing.
#[test]
fn a_transcript_filed_under_another_project_is_still_found() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join(".claude/projects/-somewhere-else");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sid-1.jsonl"), "").unwrap();

    let found = locate(dir.path(), Path::new("/home/someone/work"), "sid-1")
        .expect("the relocated transcript was not found");
    assert_eq!(found, elsewhere.join("sid-1.jsonl"));
}

#[test]
fn the_slug_follows_the_harness_own_mapping() {
    assert_eq!(
        project_slug(Path::new(
            "/home/op/Programs/my_projects/tunel/tmp/work/kill_dir"
        )),
        "-home-op-Programs-my-projects-tunel-tmp-work-kill-dir"
    );
    assert_eq!(project_slug(Path::new("/a/slug b two")), "-a-slug-b-two");
    assert_eq!(project_slug(Path::new("/a/Slug.c")), "-a-Slug-c");
}

#[test]
fn a_transcript_past_the_bound_is_refused_rather_than_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.jsonl");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_TRANSCRIPT_BYTES + 1).unwrap();
    drop(file);
    let err = read_after(
        &path,
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    )
    .expect_err("a transcript past the bound was read anyway");
    assert!(err.text.contains("past the"), "{}", err.text);
    assert_eq!(err.cause, UnreadableCause::TooLarge);
}

// -- The imported vocabulary -------------------------------------------
//
// This module produces three bodies, and the phone mirrors all three by
// hand. These tests pin the Rust side by value: the exact bytes, which keys
// go with which subtype, and which keys are omitted.

fn held(role: Role, typed: bool) -> HeldRecord {
    HeldRecord {
        uuid: "u-1".to_string(),
        at: 1_786_713_766_236,
        role,
        typed,
        message: serde_json::json!({
            "role": role.as_wire(),
            "content": [{ "type": "text", "text": "said" }],
        }),
    }
}

/// A record the model produced has five keys and no more. The two optional
/// markers are **omitted**, not written as `null` or `false`, because the
/// phone tests for their presence. A body that always carried them would
/// mark every imported record as the operator's and every turn as
/// unanswered.
#[test]
fn an_imported_record_writes_the_five_keys_its_site_wrote() {
    assert_eq!(
        record_body(&held(Role::Assistant, false), false),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "role": "assistant",
            "at": 1_786_713_766_236u64,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "said" }],
            },
        })
    );
}

#[test]
fn the_two_markers_an_imported_record_can_carry_are_the_bytes_they_were() {
    let typed = record_body(&held(Role::User, true), false);
    assert_eq!(typed["tunel_origin"], serde_json::json!("operator"));
    assert_eq!(typed.get("unanswered"), None);

    let dangling = record_body(&held(Role::User, true), true);
    assert_eq!(dangling["unanswered"], serde_json::json!(true));
    assert_eq!(dangling["tunel_origin"], serde_json::json!("operator"));
}

#[test]
fn the_two_boundaries_are_the_bytes_their_sites_wrote() {
    assert_eq!(
        boundary_body(9, 0),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "subtype": "keyboard_resume",
            "at": 9u64,
        })
    );
    assert_eq!(
        boundary_body(9, 3),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "subtype": "keyboard_resume",
            "at": 9u64,
            "unreadable_lines": 3u64,
        })
    );
    assert_eq!(
        unreadable_body(9, &Unreadable::other("the file was not there".into())),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "subtype": "unreadable",
            "at": 9u64,
            "reason": "the file was not there",
            "cause": "unreadable",
        })
    );
}

/// Neither boundary can carry the other's field. A `keyboard_resume` with a
/// `reason` would state that the transcript was read and was not. An
/// `unreadable` with a line count would claim a partial read of a file that
/// could not be opened. The `subtype`-tagged enum makes both impossible to
/// construct.
#[test]
fn neither_boundary_can_carry_the_other_ones_field() {
    for lines in [0usize, 3] {
        assert_eq!(
            boundary_body(9, lines).get("reason"),
            None,
            "a reconstructed boundary carried a failure's account"
        );
    }
    assert_eq!(
        unreadable_body(9, &Unreadable::other("why".into())).get("unreadable_lines"),
        None,
        "a transcript that could not be read reported how many of its lines would not parse"
    );
    // Deserialization also refuses a body naming one subtype and carrying
    // the other's field.
    assert!(
        serde_json::from_value::<ImportedBoundary>(serde_json::json!({
            "type": "imported", "source": "terminal",
            "subtype": "unreadable", "at": 9u64, "unreadable_lines": 3u64,
        }))
        .is_err()
    );
}

/// A body read from the wire serializes back to the same bytes, so building
/// records through these types cannot change the protocol.
#[test]
fn every_imported_body_round_trips_to_the_bytes_it_was_read_from() {
    for body in [
        record_body(&held(Role::User, true), true),
        record_body(&held(Role::Assistant, false), false),
    ] {
        let parsed: ImportedRecord = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), body);
    }
    for body in [
        boundary_body(1, 0),
        boundary_body(1, 2),
        unreadable_body(1, &Unreadable::other("why".into())),
    ] {
        let parsed: ImportedBoundary = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), body);
    }
}

/// Two code paths produce the same two words: the derive that writes the
/// record's `role` field, and `as_wire`, which writes the `role` inside the
/// message this module normalises. Both appear in the same record, and a
/// reader could not tell which one changed.
#[test]
fn a_records_two_role_words_are_the_same_word() {
    for role in [Role::User, Role::Assistant] {
        let body = record_body(&held(role, false), false);
        assert_eq!(body["role"], serde_json::json!(role.as_wire()), "{role:?}");
        assert_eq!(
            body["message"]["role"],
            serde_json::json!(role.as_wire()),
            "{role:?}"
        );
    }
}

/// The kind separates an imported record from a live one, and readers
/// dispatch on that one field. The single-variant type makes a wrong kind
/// impossible to construct, not merely absent from the code.
#[test]
fn nothing_this_module_produces_can_claim_to_have_been_witnessed() {
    for body in [
        record_body(&held(Role::User, true), false),
        boundary_body(1, 0),
        unreadable_body(1, &Unreadable::other("why".into())),
    ] {
        assert_eq!(body["type"], serde_json::json!("imported"));
        assert_eq!(body["source"], serde_json::json!("terminal"));
    }
    assert!(
        serde_json::from_value::<ImportedBoundary>(serde_json::json!({
            "type": "trace", "source": "terminal",
            "subtype": "keyboard_resume", "at": 1u64,
        }))
        .is_err(),
        "a record claiming a witnessed kind parsed as an imported one"
    );
}

#[test]
fn timestamps_read_as_the_instants_they_name() {
    assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(
        parse_iso_ms("2026-08-14T13:22:46.236Z"),
        Some(1_786_713_766_236)
    );
    // Second and microsecond precision are both valid ISO timestamps, and
    // neither may parse to a wrong instant.
    assert_eq!(
        parse_iso_ms("2026-08-14T13:22:46Z"),
        Some(1_786_713_766_000)
    );
    assert_eq!(
        parse_iso_ms("2026-08-14T13:22:46.236789Z"),
        Some(1_786_713_766_236)
    );
    // Formats the parser does not accept return `None` instead of a guess.
    assert_eq!(parse_iso_ms("2026-08-14 13:22:46.236Z"), None);
    assert_eq!(parse_iso_ms("2026-08-14T13:22:46.236+01:00"), None);
    assert_eq!(parse_iso_ms("yesterday"), None);
}

/// Tests the comparison both importers make directly instead of through a
/// file, because one of the two importers reads no file.
#[test]
fn one_comparison_answers_for_a_transcript_record_and_for_a_threads_item() {
    let since = Since {
        after_ms: 1_000,
        skip: vec!["u-1".into(), "turn-9/item-1".into()],
    };

    assert!(since.carried(999, "u-2"));
    assert!(since.carried(999, "turn-9/item-2"));
    // At the cursor's own millisecond the id decides. A record at that
    // millisecond that was not yet imported is the record that not excluding
    // the millisecond keeps.
    assert!(since.carried(1_000, "u-1"));
    assert!(!since.carried(1_000, "u-2"));
    assert!(since.carried(1_000, "turn-9/item-1"));
    assert!(!since.carried(1_000, "turn-9/item-2"));
    // After the cursor but listed by id: a record can appear later with a
    // time the import has already passed, and only the id check catches
    // it.
    assert!(since.carried(2_000, "u-1"));
    assert!(!since.carried(2_000, "u-3"));
}

/// The same item id under two different turns is two different records, and
/// a comparison that ignored the turn would drop the second.
#[test]
fn an_item_id_is_read_together_with_the_turn_it_belongs_to() {
    let since = Since {
        after_ms: 0,
        skip: vec!["turn-9/item-1".into()],
    };
    assert!(since.carried(1_000, "turn-9/item-1"));
    assert!(
        !since.carried(1_000, "turn-10/item-1"),
        "an item was excluded because a different turn had one numbered the same"
    );
}

/// The cursor lists every record at its millisecond, not only the last, so a
/// record is not excluded by a bound written for another record of the same
/// millisecond.
#[test]
fn a_cursor_accumulates_every_id_at_one_millisecond() {
    let mut cursor = None;
    advance_cursor(&mut cursor, 1_000, "a");
    advance_cursor(&mut cursor, 1_000, "b");
    assert_eq!(
        cursor,
        Some(ImportCursor {
            uuids: vec!["a".into(), "b".into()],
            at: 1_000
        })
    );
    // A later millisecond starts a new list. Earlier records are excluded by
    // time, and keeping their ids would grow the list without bound.
    advance_cursor(&mut cursor, 2_000, "c");
    assert_eq!(
        cursor,
        Some(ImportCursor {
            uuids: vec!["c".into()],
            at: 2_000
        })
    );
}

fn item(turn_id: &str, id: Option<&str>, text: &str, at: u64) -> HeldItem {
    let mut item = serde_json::json!({ "type": "agentMessage", "text": text });
    if let Some(id) = id {
        item["id"] = serde_json::Value::String(id.to_string());
    }
    HeldItem {
        turn_id: turn_id.to_string(),
        item,
        at,
    }
}

/// The bound is a turn, it excludes the turn it names, and it returns `None`
/// when the period does not contain that turn, which differs from "skip
/// nothing" and is handled separately by the caller.
#[test]
fn the_watched_bound_ends_after_the_turn_it_names() {
    let items = vec![
        item("turn-9", Some("item-1"), "watched", 1_000),
        item("turn-9", Some("item-2"), "watched too", 1_000),
        item("turn-10", Some("item-3"), "new", 2_000),
    ];
    assert_eq!(after_last_seen_turn(&items, Some("turn-9")), Some(2));
    assert_eq!(after_last_seen_turn(&items, Some("turn-10")), Some(3));
    assert_eq!(
        after_last_seen_turn(&items, Some("turn-from-another-thread")),
        None,
        "a bound naming no turn in the period must say it cannot answer, so \
         the caller falls back to the time the session went down"
    );
    assert_eq!(after_last_seen_turn(&items, None), None);
}

/// Every item of one turn carries that turn's time, and items within a turn
/// keep the order the harness returned them in. A sort on one time per turn
/// could only reorder them.
#[test]
fn a_periods_items_keep_the_order_they_arrived_in() {
    let items = vec![
        item("turn-9", Some("item-1"), "first", 2_000),
        item("turn-9", Some("item-2"), "second", 2_000),
        item("turn-10", Some("item-3"), "third", 1_000),
    ];
    let period = period_from_items(
        &items,
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    );
    assert_eq!(
        period
            .records
            .iter()
            .map(|r| r.uuid.as_str())
            .collect::<Vec<&str>>(),
        vec!["turn-9/item-1", "turn-9/item-2", "turn-10/item-3"]
    );
    assert_eq!(period.unreadable_lines, 0);
}

/// An item without an id from the harness is still imported, identified by
/// its position in its turn. Dropping it would lose it silently, and giving
/// it no id would import it again on every pick-up.
#[test]
fn an_item_with_no_id_is_carried_under_its_place_in_its_turn() {
    let items = vec![
        item("turn-9", None, "first", 1_000),
        item("turn-9", None, "second", 1_000),
        item("turn-10", None, "third", 2_000),
    ];
    let period = period_from_items(
        &items,
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    );
    assert_eq!(
        period
            .records
            .iter()
            .map(|r| r.uuid.as_str())
            .collect::<Vec<&str>>(),
        vec!["turn-9/#0", "turn-9/#1", "turn-10/#0"]
    );
}

/// A period whose items arrived twice (a shim that sent them again, a buffer
/// kept past its period) imports them once. The cursor cannot filter this
/// case, because it is not updated while a period is built.
#[test]
fn an_item_that_arrives_twice_in_one_period_is_carried_once() {
    let items = vec![
        item("turn-9", Some("item-1"), "said once", 1_000),
        item("turn-9", Some("item-1"), "said once", 1_000),
    ];
    let period = period_from_items(
        &items,
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    );
    assert_eq!(
        period
            .records
            .iter()
            .map(|r| r.uuid.as_str())
            .collect::<Vec<&str>>(),
        vec!["turn-9/item-1"]
    );
}

/// Text a person typed starts an exchange, and every other item is the
/// harness's part of it. The tail split relies on this, so the inline view
/// shows a question with its answer.
#[test]
fn a_typed_prompt_is_what_begins_an_exchange_in_a_resumed_thread() {
    let typed = HeldItem {
        turn_id: "turn-9".into(),
        item: serde_json::json!({
            "type": "userMessage",
            "id": "item-1",
            "content": [{ "type": "text", "text": "what I asked" }],
        }),
        at: 1_000,
    };
    let period = period_from_items(
        &[
            typed,
            item("turn-9", Some("item-2"), "what it said back", 1_000),
            item("turn-9", Some("item-3"), "and then this", 1_000),
        ],
        &Since {
            after_ms: 0,
            skip: Vec::new(),
        },
    );
    assert!(period.records[0].typed);
    assert!(matches!(period.records[0].role, Role::User));
    assert!(!period.records[1].typed);
    assert!(matches!(period.records[1].role, Role::Assistant));
    assert_eq!(period.tail_from, 0, "the last exchange is the whole period");
    assert_eq!(period.unanswered, None, "the prompt was answered");
}

/// The two bodies an import can write share the three keys that identify an
/// imported record, and differ only in the key that holds the content.
#[test]
fn an_imported_item_declares_itself_the_way_an_imported_record_does() {
    let rec = HeldRecord {
        uuid: "turn-9/item-1".into(),
        at: 1_700_000_000_000,
        role: Role::User,
        typed: true,
        message: serde_json::json!({ "type": "userMessage", "id": "item-1" }),
    };
    assert_eq!(
        item_body(&rec, false),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "at": 1_700_000_000_000u64,
            "item": { "type": "userMessage", "id": "item-1" },
            "tunel_origin": "operator",
        })
    );
    // `unanswered` is written only when true, and the operator marker is set
    // as on the operator's own text.
    assert_eq!(
        item_body(
            &HeldRecord {
                typed: false,
                ..rec.clone()
            },
            true
        ),
        serde_json::json!({
            "type": "imported",
            "source": "terminal",
            "at": 1_700_000_000_000u64,
            "item": { "type": "userMessage", "id": "item-1" },
            "unanswered": true,
        })
    );
}

// -- A found session's transcript --------------------------------------
//
// Several Claude Code experiments launched by a resident were not detected by tunel.
// These tests read such a session's conversation from the harness's own file. Every
// fixture line has a fixed size independent of this module's constants.

/// The size of every ordinary fixture line, newline included.
const LINE: usize = 4096;
/// A budget two fixture records fit inside and three do not.
const TWO_RECORDS: usize = 10_000;
/// A budget one fixture record fits inside and two do not.
const ONE_RECORD: usize = 5_000;
const CWD: &str = "/home/op/project";
const U: &str = "0b4c5f1e-2a3d-4e6f-8a9b-0c1d2e3f4a5b";
const V: &str = "9e8d7c6b-5a49-4382-9170-6f5e4d3c2b1a";

fn sized_line(label: &str, cwd: &str, size: usize) -> String {
    let build = |text: &str| {
        serde_json::json!({
            "parentUuid": null,
            "isSidechain": false,
            "type": "assistant",
            "uuid": format!("uuid-{label}"),
            "timestamp": "2026-10-27T10:00:00.000Z",
            "cwd": cwd,
            "sessionId": U,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }],
            },
        })
        .to_string()
    };
    let bare = build(&format!("{label} "));
    assert!(
        bare.len() < size,
        "a fixture line cannot be made that small"
    );
    let text = format!("{label} {}", "x".repeat(size - 1 - bare.len()));
    let line = build(&text) + "\n";
    assert_eq!(line.len(), size);
    line
}

fn line(label: &str) -> String {
    sized_line(label, CWD, LINE)
}

fn sidecar() -> String {
    serde_json::json!({ "type": "last-prompt", "lastPrompt": "x", "sessionId": U }).to_string()
        + "\n"
}

/// The label a served record was written with.
fn label_of(rec: &serde_json::Value) -> String {
    rec["message"]["content"][0]["text"]
        .as_str()
        .and_then(|t| t.split(' ').next())
        .unwrap_or_default()
        .to_string()
}

fn labels(page: &FoundPage) -> Vec<String> {
    page.records.iter().map(label_of).collect()
}

fn transcript_with(text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    std::fs::create_dir_all(projects.join("-home-op-project")).unwrap();
    std::fs::write(
        projects.join("-home-op-project").join(format!("{U}.jsonl")),
        text,
    )
    .unwrap();
    (dir, projects)
}

fn lines(labels: &[&str]) -> String {
    labels.iter().map(|l| line(l)).collect()
}

fn open_u(projects: &Path) -> std::fs::File {
    open_found_transcript(projects, U)
        .expect("the transcript could be opened")
        .expect("the transcript was found")
}

fn page(file: &std::fs::File, cursor: PageCursor, budget: usize) -> FoundPage {
    found_page(file, cursor, budget, Path::new(CWD))
        .expect("the page could be read")
        .expect("the transcript has a conversation")
}

fn append(projects: &Path, text: &str) {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(projects.join("-home-op-project").join(format!("{U}.jsonl")))
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[test]
fn found_transcript_is_found_in_any_project_directory() {
    let (_dir, projects) = transcript_with(&lines(&["r0"]));
    std::fs::create_dir_all(projects.join("-some-other-place")).unwrap();
    let file = open_u(&projects);
    assert_eq!(labels(&page(&file, PageCursor::Tail, TWO_RECORDS)), ["r0"]);
}

#[test]
fn found_transcript_is_none_before_the_first_turn() {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    assert!(
        open_found_transcript(&projects, U).unwrap().is_none(),
        "no projects directory at all is a transcript not written yet"
    );
    std::fs::create_dir_all(projects.join("-home-op-project")).unwrap();
    assert!(open_found_transcript(&projects, U).unwrap().is_none());
}

#[test]
fn found_transcript_refuses_a_symlinked_leaf_and_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    let project = projects.join("-home-op-project");
    std::fs::create_dir_all(&project).unwrap();
    let elsewhere = dir.path().join("elsewhere.jsonl");
    std::fs::write(&elsewhere, line("r0")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, project.join(format!("{U}.jsonl"))).unwrap();
    assert!(
        open_found_transcript(&projects, U).is_err(),
        "a symlinked transcript was followed"
    );

    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    std::fs::create_dir_all(projects.join("-home-op-project").join(format!("{U}.jsonl"))).unwrap();
    assert!(
        open_found_transcript(&projects, U).is_err(),
        "a directory named like a transcript was opened as one"
    );
}

#[test]
fn found_transcript_refuses_a_symlinked_project_directory() {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join(format!("{U}.jsonl")), line("r0")).unwrap();
    std::os::unix::fs::symlink(&outside, projects.join("-home-op-project")).unwrap();
    assert!(
        open_found_transcript(&projects, U).unwrap().is_none(),
        "a transcript was opened through a symlinked project directory"
    );
}

#[test]
fn found_transcript_never_reads_a_sibling_session() {
    let (_dir, projects) = transcript_with(&lines(&["u0", "u1"]));
    std::fs::write(
        projects.join("-home-op-project").join(format!("{V}.jsonl")),
        lines(&["v0", "v1"]),
    )
    .unwrap();
    let file = open_u(&projects);
    assert_eq!(
        labels(&page(&file, PageCursor::Tail, TWO_RECORDS)),
        ["u0", "u1"]
    );
}

#[test]
fn found_page_reads_the_descriptor_it_was_given() {
    let (dir, projects) = transcript_with(&lines(&["r0", "r1"]));
    let file = open_u(&projects);
    let replacement = dir.path().join("replacement.jsonl");
    std::fs::write(&replacement, lines(&["n0", "n1"])).unwrap();
    std::fs::rename(
        &replacement,
        projects.join("-home-op-project").join(format!("{U}.jsonl")),
    )
    .unwrap();
    assert_eq!(
        labels(&page(&file, PageCursor::Tail, TWO_RECORDS)),
        ["r0", "r1"],
        "the page was read from a file other than the one opened"
    );
}

#[test]
fn found_page_stops_at_the_size_it_saw() {
    let (_dir, projects) = transcript_with(&lines(&["r0"]));
    let file = open_u(&projects);
    // The file grows after the open. The page uses the size `fstat` reported
    // on the descriptor at the call.
    append(&projects, &line("r1"));
    let p = page(&file, PageCursor::Tail, TWO_RECORDS);
    assert_eq!(p.size, (2 * LINE) as u64);
    assert_eq!(p.end, p.size);
    assert_eq!(labels(&p), ["r0", "r1"]);
}

#[test]
fn found_page_tail_is_the_newest_complete_lines_that_fit() {
    let (_dir, projects) = transcript_with(&lines(&["r0", "r1", "r2", "r3", "r4", "r5"]));
    let file = open_u(&projects);
    let p = page(&file, PageCursor::Tail, TWO_RECORDS);
    assert_eq!(labels(&p), ["r4", "r5"], "oldest first, newest last");
    assert_eq!(p.from, (4 * LINE) as u64);
    assert_eq!(p.end, (6 * LINE) as u64);
    let spent: usize = p
        .records
        .iter()
        .map(|r| serde_json::to_string(r).unwrap().len() + 1)
        .sum();
    assert!(
        spent <= TWO_RECORDS,
        "{spent} bytes served under {TWO_RECORDS}"
    );
}

#[test]
fn found_page_tail_never_includes_a_half_written_line() {
    let whole = line("r2");
    let (_dir, projects) = transcript_with(&(lines(&["r0", "r1"]) + &whole[..whole.len() / 2]));
    let file = open_u(&projects);
    let p = page(&file, PageCursor::Tail, TWO_RECORDS);
    assert_eq!(labels(&p), ["r0", "r1"]);
    assert_eq!(
        p.end,
        (2 * LINE) as u64,
        "the page ran into a line still being written"
    );
}

#[test]
fn found_page_before_starts_where_the_last_one_began() {
    let (_dir, projects) = transcript_with(&lines(&["r0", "r1", "r2", "r3", "r4", "r5"]));
    let file = open_u(&projects);
    let newest = page(&file, PageCursor::Tail, TWO_RECORDS);
    let older = page(&file, PageCursor::Before(newest.from), TWO_RECORDS);
    assert_eq!(labels(&older), ["r2", "r3"]);
    assert_eq!(older.end, newest.from, "a gap or an overlap between pages");
    assert_eq!(older.from, (2 * LINE) as u64);
    let oldest = page(&file, PageCursor::Before(older.from), TWO_RECORDS);
    assert_eq!(labels(&oldest), ["r0", "r1"]);
    assert_eq!(oldest.from, 0);
    let nothing = page(&file, PageCursor::Before(0), TWO_RECORDS);
    assert!(nothing.records.is_empty());
    assert_eq!((nothing.from, nothing.end), (0, 0));
}

#[test]
fn found_page_after_returns_only_complete_lines_appended_since() {
    let (_dir, projects) = transcript_with(&lines(&["r0", "r1", "r2"]));
    let file = open_u(&projects);
    let first = page(&file, PageCursor::Tail, TWO_RECORDS);
    assert_eq!(first.end, (3 * LINE) as u64);
    let partial = line("r5");
    append(&projects, &(lines(&["r3", "r4"]) + &partial[..100]));
    let next = page(&file, PageCursor::After(first.end), TWO_RECORDS);
    assert_eq!(labels(&next), ["r3", "r4"]);
    assert_eq!(next.from, first.end);
    assert_eq!(
        next.end,
        (5 * LINE) as u64,
        "the page ran into a line still being written"
    );
}

#[test]
fn found_page_after_returns_a_completed_line_exactly_once() {
    let whole = line("r1");
    let (_dir, projects) = transcript_with(&(line("r0") + &whole[..100]));
    let file = open_u(&projects);
    let first = page(&file, PageCursor::Tail, TWO_RECORDS);
    assert_eq!(labels(&first), ["r0"]);
    append(&projects, &whole[100..]);
    let next = page(&file, PageCursor::After(first.end), TWO_RECORDS);
    assert_eq!(labels(&next), ["r1"]);
    let again = page(&file, PageCursor::After(next.end), TWO_RECORDS);
    assert!(
        again.records.is_empty(),
        "a completed line was served twice"
    );
    assert_eq!(again.end, next.end);
}

#[test]
fn found_page_steps_over_a_line_larger_than_the_budget_in_both_directions() {
    let big = sized_line("big", CWD, 4 * LINE);
    let (_dir, projects) = transcript_with(&(line("r0") + &big + &line("r2")));
    let file = open_u(&projects);
    let r2_starts = (LINE + 4 * LINE) as u64;

    let newest = page(&file, PageCursor::Tail, ONE_RECORD);
    assert_eq!(labels(&newest), ["r2"]);
    assert_eq!(newest.too_large, 1);
    assert_eq!(
        newest.from, LINE as u64,
        "reading back did not step over the large line"
    );
    let older = page(&file, PageCursor::Before(newest.from), ONE_RECORD);
    assert_eq!(labels(&older), ["r0"]);
    assert_eq!(older.from, 0);

    let forward = page(&file, PageCursor::After(0), ONE_RECORD);
    assert_eq!(labels(&forward), ["r0"]);
    assert_eq!(forward.too_large, 1);
    assert_eq!(
        forward.end, r2_starts,
        "reading forward did not step over the large line"
    );
    let rest = page(&file, PageCursor::After(forward.end), ONE_RECORD);
    assert_eq!(labels(&rest), ["r2"]);
}

#[test]
fn found_page_refuses_a_cursor_that_is_not_a_line_start() {
    let (_dir, projects) = transcript_with(&lines(&["r0", "r1"]));
    let file = open_u(&projects);
    for cursor in [
        PageCursor::Before(100),
        PageCursor::After(100),
        PageCursor::After((3 * LINE) as u64),
    ] {
        assert!(
            found_page(&file, cursor, TWO_RECORDS, Path::new(CWD)).is_err(),
            "a cursor inside a line, or past the end, was read from"
        );
    }
}

/// Measured on 2026-10-27: a transcript's `cwd` follows the harness's
/// shell, so later lines carry subdirectories the model moved into while
/// the process's own directory stays where it started.
#[test]
fn found_page_serves_a_transcript_whose_first_line_matches_though_later_lines_moved() {
    let (_dir, projects) = transcript_with(
        &(sidecar()
            + &line("r0")
            + &sized_line("r1", "/home/op/project/sub", LINE)
            + &sized_line("r2", "/somewhere/else", LINE)),
    );
    let file = open_u(&projects);
    let p = page(&file, PageCursor::After(0), 3 * LINE);
    assert_eq!(labels(&p), ["r0", "r1", "r2"]);
}

#[test]
fn found_page_refuses_a_transcript_whose_first_line_is_another_directory() {
    let (_dir, projects) = transcript_with(
        &(sidecar() + &sized_line("r0", "/home/op/project/sub", LINE) + &line("r1")),
    );
    let file = open_u(&projects);
    assert!(found_page(&file, PageCursor::Tail, TWO_RECORDS, Path::new(CWD)).is_err());
}

#[test]
fn found_page_refuses_a_transcript_from_another_directory() {
    let (_dir, projects) = transcript_with(
        &(sized_line("r0", "/elsewhere", LINE) + &sized_line("r1", "/elsewhere", LINE)),
    );
    let file = open_u(&projects);
    assert!(
        found_page(&file, PageCursor::Tail, TWO_RECORDS, Path::new(CWD)).is_err(),
        "a transcript with this session id, started in another directory, was served"
    );
}

#[test]
fn found_page_with_no_conversational_line_is_not_yet() {
    let whole = line("r0");
    for text in [
        String::new(),
        sidecar() + &sidecar(),
        sidecar() + &whole[..100],
    ] {
        let (_dir, projects) = transcript_with(&text);
        let file = open_u(&projects);
        assert!(
            found_page(&file, PageCursor::Tail, TWO_RECORDS, Path::new(CWD))
                .expect("an empty conversation is not unreadable")
                .is_none(),
            "a transcript with no complete conversational line was answered as one"
        );
    }
}

/// The search for the first conversational line reads a bounded prefix.
/// Five MiB of sidecar lines with no conversation exceeds it.
#[test]
fn found_page_gives_up_looking_for_the_first_line_past_its_bound() {
    let filler =
        serde_json::json!({ "type": "attachment", "pad": "x".repeat(1000) }).to_string() + "\n";
    let text = filler.repeat(5 * 1024 * 1024 / filler.len() + 1) + &line("r0");
    let (_dir, projects) = transcript_with(&text);
    let file = open_u(&projects);
    assert!(found_page(&file, PageCursor::Tail, TWO_RECORDS, Path::new(CWD)).is_err());
}

#[test]
fn found_page_over_the_bound_is_unreadable() {
    let (_dir, projects) = transcript_with(&line("r0"));
    let file = open_u(&projects);
    std::fs::OpenOptions::new()
        .write(true)
        .open(projects.join("-home-op-project").join(format!("{U}.jsonl")))
        .unwrap()
        .set_len(MAX_TRANSCRIPT_BYTES + 1)
        .unwrap();
    assert!(found_page(&file, PageCursor::Tail, TWO_RECORDS, Path::new(CWD)).is_err());
}

/// The operator's requirement: prompts typed into a found session are shown
/// as user prompts without the operator's own-message styling.
#[test]
fn found_record_does_not_mark_a_typed_prompt_as_the_operators() {
    let typed = serde_json::json!({
        "type": "user",
        "uuid": "u-1",
        "timestamp": "2026-10-27T10:00:00.000Z",
        "cwd": CWD,
        "message": { "role": "user", "content": "hello" },
    });
    assert_eq!(
        found_record(&typed),
        Some(serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
            "timestamp": "2026-10-27T10:00:00.000Z",
            "typed": true,
        }))
    );
}

fn user_line(content: serde_json::Value, markers: serde_json::Value) -> serde_json::Value {
    let mut rec = serde_json::json!({
        "type": "user",
        "uuid": "u-1",
        "timestamp": "2026-10-27T10:00:00.000Z",
        "cwd": CWD,
        "message": { "role": "user", "content": content },
    });
    for (k, v) in markers.as_object().unwrap() {
        rec[k] = v.clone();
    }
    rec
}

fn served_typed(line: &serde_json::Value) -> serde_json::Value {
    found_record(line).expect("a conversational line is served")["typed"].clone()
}

/// The operator's requirement: a found session is shown "like a session",
/// with prompts typed into it as prompts and everything the harness wrote
/// into its own conversation folded as the live session view folds it. The
/// test checks `typed` on each served record for every line shape measured
/// in the development machine's transcripts.
#[test]
fn found_record_says_typed_only_for_what_a_person_typed() {
    let typed = serde_json::json!(true);
    let not = serde_json::json!(false);
    let human = serde_json::json!({ "promptSource": "typed", "origin": { "kind": "human" } });
    assert_eq!(served_typed(&user_line("fix it".into(), human)), typed);

    // A finished background task, in both marker spellings measured.
    let note = serde_json::json!("<task-notification>done</task-notification>");
    for markers in [
        serde_json::json!({ "promptSource": "system", "origin": { "kind": "task-notification" } }),
        serde_json::json!({ "promptSource": "sdk", "origin": { "kind": "task-notification" } }),
    ] {
        assert_eq!(served_typed(&user_line(note.clone(), markers)), not);
    }
    // A message a driving program wrote on the harness's stdin.
    assert_eq!(
        served_typed(&user_line(
            "go on".into(),
            serde_json::json!({ "promptSource": "sdk" })
        )),
        not
    );
    assert_eq!(
        served_typed(&user_line(
            serde_json::json!([{ "type": "text", "text": "go on" }]),
            serde_json::json!({ "promptSource": "sdk" })
        )),
        not
    );
    let none = serde_json::json!({});
    for content in [
        "<command-name>/model</command-name>",
        "<local-command-stdout>ok</local-command-stdout>",
        "  <bash-input>ls</bash-input>",
    ] {
        assert_eq!(
            served_typed(&user_line(content.into(), none.clone())),
            not,
            "{content}"
        );
    }
    assert_eq!(
        served_typed(&user_line(
            "summary".into(),
            serde_json::json!({ "isCompactSummary": true })
        )),
        not
    );
    assert_eq!(
        served_typed(&user_line(
            serde_json::json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
            none.clone()
        )),
        not
    );
    // A build that wrote no markers: a plain string is still a prompt.
    assert_eq!(
        served_typed(&user_line("/compact".into(), none.clone())),
        typed
    );
    assert_eq!(served_typed(&user_line("fix it".into(), none)), typed);
}

#[test]
fn found_record_never_says_an_assistant_line_was_typed() {
    let reply = serde_json::json!({
        "type": "assistant",
        "uuid": "u-2",
        "timestamp": "2026-10-27T10:00:00.000Z",
        "promptSource": "typed",
        "origin": { "kind": "human" },
        "message": { "role": "assistant", "model": "m", "content": "hi" },
    });
    assert_eq!(served_typed(&reply), serde_json::json!(false));
}

#[test]
fn found_record_leaves_out_sidechain_and_meta_lines() {
    let base = |extra: serde_json::Value| {
        let mut rec = serde_json::json!({
            "type": "assistant",
            "uuid": "u-1",
            "timestamp": "2026-10-27T10:00:00.000Z",
            "message": { "role": "assistant", "model": "m", "content": [{ "type": "text", "text": "t" }] },
        });
        for (k, v) in extra.as_object().unwrap() {
            rec[k] = v.clone();
        }
        rec
    };
    assert!(found_record(&base(serde_json::json!({}))).is_some());
    assert!(found_record(&base(serde_json::json!({ "isSidechain": true }))).is_none());
    assert!(found_record(&base(serde_json::json!({ "isMeta": true }))).is_none());
    assert!(found_record(&base(serde_json::json!({ "isApiErrorMessage": true }))).is_none());
    assert!(found_record(&sidecar_value()).is_none());
}

fn sidecar_value() -> serde_json::Value {
    serde_json::from_str(sidecar().trim_end()).unwrap()
}

#[test]
fn found_page_counts_a_conversational_line_it_cannot_place() {
    let no_time = serde_json::json!({
        "type": "assistant",
        "uuid": "u-9",
        "cwd": CWD,
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "t" }] },
    })
    .to_string()
        + "\n";
    let (_dir, projects) =
        transcript_with(&(line("r0") + &no_time + "{\"type\":\"assis\n" + &line("r1")));
    let file = open_u(&projects);
    let p = page(&file, PageCursor::After(0), 3 * LINE);
    assert_eq!(labels(&p), ["r0", "r1"]);
    assert_eq!(p.unreadable_lines, 2);
}

/// A `user` line labelled `img` whose `tool_result` carries a base64 PNG,
/// padded to exactly `size` bytes including its newline, and the length of
/// its base64.
fn image_line(size: usize) -> (String, usize) {
    let build = |data: &str| {
        serde_json::json!({
            "type": "user",
            "uuid": "uuid-img",
            "timestamp": "2026-10-27T10:00:00.000Z",
            "cwd": CWD,
            "sessionId": U,
            "message": { "role": "user", "content": [
                { "type": "text", "text": "img words" },
                { "type": "tool_result", "tool_use_id": "t1", "content": [
                    { "type": "image", "source": {
                        "type": "base64", "media_type": "image/png", "data": data,
                    }},
                ]},
            ]},
        })
        .to_string()
    };
    let len = size - 1 - build("").len();
    let line = build(&"A".repeat(len)) + "\n";
    assert_eq!(line.len(), size);
    (line, len)
}

/// The operator's requirement: a found conversation shows an image as the
/// same one-line placeholder a resident's conversation does
/// ("Yes, same placeholder"). The test pages
/// backward and forward around an image line whose raw size is just under
/// the budget, and one whose raw size exceeds it. The budget is measured on
/// the record as served, so the image is never skipped as too large, and the
/// cursors (line starts in the raw file) still return every record once.
#[test]
fn found_page_serves_an_image_as_its_placeholder_and_pages_each_record_once() {
    for size in [TWO_RECORDS - 500, 3 * TWO_RECORDS] {
        let (img, len) = image_line(size);
        let text = lines(&["r0", "r1"]) + &img + &lines(&["r3", "r4"]);
        let (_dir, projects) = transcript_with(&text);
        let file = open_u(&projects);
        let img_starts = (2 * LINE) as u64;
        let r3_starts = img_starts + size as u64;

        let newest = page(&file, PageCursor::Tail, TWO_RECORDS);
        assert_eq!(labels(&newest), ["img", "r3", "r4"], "raw size {size}");
        assert_eq!(newest.too_large, 0, "raw size {size}");
        assert_eq!(newest.from, img_starts);
        let older = page(&file, PageCursor::Before(newest.from), TWO_RECORDS);
        assert_eq!(labels(&older), ["r0", "r1"]);
        assert_eq!(older.from, 0);

        let forward = page(&file, PageCursor::After(0), TWO_RECORDS);
        assert_eq!(labels(&forward), ["r0", "r1", "img"], "raw size {size}");
        assert_eq!(forward.end, r3_starts);
        let rest = page(&file, PageCursor::After(forward.end), TWO_RECORDS);
        assert_eq!(labels(&rest), ["r3", "r4"]);

        let served = &newest.records[0]["message"]["content"];
        assert_eq!(
            served[1]["content"][0],
            serde_json::json!({
                "type": "text",
                "text": crate::trace_images::image_placeholder(Some("image/png"), len, 0),
            })
        );
        assert_eq!(served[0]["text"], "img words");
        assert!(
            !serde_json::to_string(&newest.records)
                .unwrap()
                .contains("AAAA"),
            "the base64 was served"
        );
    }
}

#[test]
fn an_imported_task_notification_is_not_the_operators_words() {
    for source in ["system", "sdk"] {
        for answered in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("notification.jsonl");
            let mut records = vec![
                serde_json::json!({
                    "type": "user", "uuid": "human", "timestamp": "2026-11-29T09:00:00.000Z",
                    "promptSource": "typed", "origin": {"kind": "human"},
                    "message": {"role": "user", "content": "Check the totals"}
                }),
                serde_json::json!({
                    "type": "assistant", "uuid": "reply", "timestamp": "2026-11-29T09:00:01.000Z",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "Checking"}]}
                }),
                serde_json::json!({
                    "type": "user", "uuid": "notification", "timestamp": "2026-11-29T09:00:02.000Z",
                    "promptSource": source, "origin": {"kind": "task-notification"},
                    "message": {"role": "user", "content": "<task-notification>Done</task-notification>"}
                }),
            ];
            if answered {
                records.push(serde_json::json!({
                    "type": "assistant", "uuid": "last", "timestamp": "2026-11-29T09:00:03.000Z",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "The totals match"}]}
                }));
            }
            std::fs::write(
                &path,
                records
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            let held = from_start(&path);
            assert_eq!(
                held.records.iter().map(|r| r.typed).collect::<Vec<_>>(),
                if answered {
                    vec![true, false, false, false]
                } else {
                    vec![true, false, false]
                },
                "source={source}, answered={answered}"
            );
            assert_eq!(held.tail_from, 0);
            assert_eq!(held.unanswered, None);
            let origins: Vec<_> = held
                .records
                .iter()
                .map(|r| record_body(r, false)["tunel_origin"].clone())
                .collect();
            assert_eq!(
                origins,
                if answered {
                    vec![
                        serde_json::json!("operator"),
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                    ]
                } else {
                    vec![
                        serde_json::json!("operator"),
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                    ]
                }
            );
        }
    }
    let program = serde_json::json!({
        "type": "user", "uuid": "program", "timestamp": "2026-11-29T09:00:00.000Z",
        "promptSource": "sdk", "message": {"role": "user", "content": "Check the totals"}
    });
    let held = held_record(&program).unwrap();
    assert!(!held.typed);
    assert!(record_body(&held, false).get("tunel_origin").is_none());
}

#[test]
fn the_recorded_sdk_prompts_are_not_imported_as_the_operators_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recorded.jsonl");
    std::fs::write(&path, REAL).unwrap();
    let held = from_start(&path);
    assert_eq!(
        held.records.iter().map(|r| r.typed).collect::<Vec<_>>(),
        [false, false, false, false, true, false, false, false]
    );
    assert_eq!(held.tail_from, 4);
    assert_eq!(held.unanswered, None);
}

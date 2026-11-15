//! What a server→device body is allowed to say.
//!
//! Every accepted exemplar here is the **literal body a construction site
//! builds today**, copied from it rather than invented, and each is asserted
//! twice: that it reads back into the type, and that the type writes it out
//! again byte for byte. A payload type that parsed the wire but re-emitted a
//! different shape would silently rewrite the protocol the first time a
//! handler was ported onto it.
//!
//! Three rules are on trial, and the tests are grouped by them:
//!
//! * **present-but-wrongly-typed is refused** — the shape of all three of this
//!   round's live defects, where a field of the wrong type was read through a
//!   default and acted on;
//! * **absent is tolerated**, so a server that predates a field is still
//!   legible, which is what allows an additive change without a version bump;
//! * **unknown fields are tolerated**, everywhere. Only a *signed* payload is
//!   closed, and none of these is signed.
//!
//! `null` is the fourth case and it does not follow from the other three, so
//! it is asserted field by field: it is refused wherever the server never
//! sends one, and accepted at the exactly three places the server does.

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::harness::Harness;
use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::{
    Activity, ApprovalAck, ChatAck, CommandAck, CompactAck, CompactResult, Entry, ExecutionKind,
    FileEntry, FileListing, FileWindow, ForgetManyAck, FoundTranscript, HarnessModelAck,
    HarnessModelResult, Heartbeat, LaunchAck, Listing, ModelRow, NativeState, NotifyState,
    PayloadError, PreviewReady, Refused, ResidentCapabilities, ResidentExited, ResidentOrigin,
    ServerPayload, APPROVAL_ACK, CHAT_ACK, FILE_LISTING, FILE_WINDOW, FORGET_ACK, FORGET_MANY_ACK,
    FOUND_TRANSCRIPT, FOUND_TRANSCRIPT_REFUSALS, HEARTBEAT, LAUNCH_ACK, LISTING, MODELS,
    NOTIFY_STATE, PREVIEW_READY, REFUSED, RESIDENT_EXITED, RESUME_ACK, STOP_ACK,
};

/// A whole record on the control channel: what every one of these kinds
/// actually rides in.
fn frame_of(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 7,
        ts: now_ms(),
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Reads a body the way a device does, through the frame that carried it.
fn read<P: ServerPayload>(kind: &str, body: serde_json::Value) -> Result<P, PayloadError> {
    P::from_frame(&frame_of(kind, body))
}

fn refused<P: ServerPayload + std::fmt::Debug>(
    kind: &str,
    body: serde_json::Value,
) -> PayloadError {
    match read::<P>(kind, body.clone()) {
        Ok(value) => panic!("{body} was accepted as {value:?}"),
        Err(err) => err,
    }
}

// ------------------------------------------------------- what is on the wire

#[test]
fn a_command_ack_is_the_same_shape_under_three_kinds() {
    // `commands.rs` builds stop, resume and forget acks from one shape.
    for kind in [STOP_ACK, RESUME_ACK, FORGET_ACK] {
        let body = serde_json::json!({
            "model_id": "tunel-a1b2", "nonce": "n1", "result": "stopped"
        });
        let ack: CommandAck = read(kind, body.clone()).expect("the shape the daemon builds");
        assert_eq!(ack.model_id, "tunel-a1b2");
        assert_eq!(ack.nonce, "n1");
        assert_eq!(ack.result, "stopped");
        assert_eq!(ack.to_body(), body, "{kind} must go back out unchanged");
    }
}

#[test]
fn a_chat_ack_says_whether_the_words_landed() {
    // The undelivered shape, whose `reason` the daemon sends as an explicit
    // null when it has nothing to say.
    let body = serde_json::json!({
        "model_id": "m1", "nonce": "n1", "delivered": false, "reason": serde_json::Value::Null
    });
    let ack: ChatAck = read(CHAT_ACK, body.clone()).expect("the shape the daemon builds");
    assert!(!ack.delivered);
    assert_eq!(ack.reason, None);
    assert_eq!(ack.to_body(), body, "the null must survive the round trip");

    let delivered = serde_json::json!({
        "model_id": "m1", "nonce": "n2", "delivered": true, "reason": "held"
    });
    let ack: ChatAck = read(CHAT_ACK, delivered.clone()).expect("the delivered shape");
    assert!(ack.delivered);
    assert_eq!(ack.reason.as_deref(), Some("held"));
    assert_eq!(ack.to_body(), delivered);
}

#[test]
fn a_launch_ack_names_either_the_session_or_the_reason() {
    let started =
        serde_json::json!({ "nonce": "n1", "result": "started", "model_id": "tunel-a1b2" });
    let ack: LaunchAck = read(LAUNCH_ACK, started.clone()).expect("the success shape");
    assert_eq!(ack.model_id.as_deref(), Some("tunel-a1b2"));
    assert_eq!(ack.reason, None);
    // A launch that started carries no `reason` key at all, not a null one.
    assert_eq!(ack.to_body(), started);

    let refused =
        serde_json::json!({ "nonce": "n1", "result": "refused", "reason": "no such directory" });
    let ack: LaunchAck = read(LAUNCH_ACK, refused.clone()).expect("the refusal shape");
    assert_eq!(ack.model_id, None);
    assert_eq!(ack.reason.as_deref(), Some("no such directory"));
    assert_eq!(ack.to_body(), refused);
}

#[test]
fn forget_many_ack_round_trips_each_result_in_request_order() {
    let body = serde_json::json!({
        "nonce": "n1",
        "results": [
            { "model_id": "m2", "result": "removed" },
            { "model_id": "m1", "result": "has-children" },
            { "model_id": "m3", "result": "future-result" }
        ]
    });
    let ack: ForgetManyAck = read("forget_many_ack", body.clone()).expect("valid per-id results");
    assert_eq!(ack.nonce, "n1");
    assert_eq!(ack.results[0].model_id, "m2");
    assert_eq!(ack.results[1].model_id, "m1");
    assert_eq!(ack.results[2].result, "future-result");
    assert_eq!(ack.to_body(), body);
}

#[test]
fn a_listing_carries_the_directory_it_read() {
    let body = serde_json::json!({
        "path": "/srv/work/a",
        "parent": "/srv/work",
        "root": "/srv/work",
        "here_sessions": 1,
        "entries": [{ "name": "b", "sessions": 0, "modified": 1_700_000_000_000u64 }],
        "nonce": "n1",
    });
    let listing: Listing = read(LISTING, body.clone()).expect("the shape `serve_browse` builds");
    assert_eq!(listing.path, "/srv/work/a");
    assert_eq!(listing.parent.as_deref(), Some("/srv/work"));
    assert_eq!(listing.here_sessions, Some(1));
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "b");
    assert_eq!(listing.to_body(), body);
}

#[test]
fn a_refused_listing_carries_no_root_and_no_here_sessions() {
    // The error arm of `serve_browse` omits both fields outright, so a type
    // that required either would refuse every browse failure — the answer the
    // operator most needs to see.
    let body = serde_json::json!({
        "path": "/srv/work/gone",
        "parent": serde_json::Value::Null,
        "entries": [],
        "error": "no such directory",
    });
    let listing: Listing = read(LISTING, body.clone()).expect("the shape a browse failure builds");
    assert_eq!(listing.root, None);
    assert_eq!(listing.here_sessions, None);
    assert_eq!(listing.parent, None);
    assert_eq!(listing.error.as_deref(), Some("no such directory"));
    assert_eq!(listing.to_body(), body);
}

// The three bodies a file explorer inside a conversation is answered with.
// Unlike every other exemplar in this file these are not copied from a
// construction site, because none exists yet: they are the shapes the design
// states, and the handler that comes to build them is held to these bytes
// rather than the other way round.

#[test]
fn a_file_listing_carries_one_directory_inside_a_session() {
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        // Relative to the session root, so that nothing above the resident's
        // own directory is nameable in what the phone holds; "" is the root.
        "path": "src",
        "entries": [
            { "name": "views", "kind": "dir", "size": 4096, "modified": 1_700_000_000_000u64 },
            { "name": "main.rs", "kind": "file", "size": 128, "modified": 1_700_000_000_001u64 },
        ],
        "nonce": "n1",
    });
    let listing: FileListing = read(FILE_LISTING, body.clone()).expect("the shape a read builds");
    assert_eq!(listing.path, "src");
    assert_eq!(listing.entries.len(), 2);
    assert_eq!(listing.entries[0].kind, "dir");
    assert_eq!(listing.entries[1].size, 128);
    // An uncapped listing carries no `truncated` key at all, rather than a
    // zero: a count of what was left out is a thing to say only when something
    // was.
    assert_eq!(listing.truncated, None);
    assert_eq!(listing.to_body(), body);
}

#[test]
fn a_capped_file_listing_says_how_many_it_left_out() {
    // Without a cap a `node_modules` listing exceeds what the link will carry
    // and is replaced wholesale by the oversize marker, so the directory can
    // never be seen at all. The count is what lets the app say so.
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        "path": "node_modules",
        "entries": [{ "name": "a", "kind": "dir", "size": 4096, "modified": 1u64 }],
        "truncated": 3_141u64,
        "nonce": "n1",
    });
    let listing: FileListing = read(FILE_LISTING, body.clone()).expect("the capped shape");
    assert_eq!(listing.truncated, Some(3_141));
    assert_eq!(listing.to_body(), body);
}

#[test]
fn a_failed_file_listing_carries_the_reason_and_no_entries() {
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        "path": "gone",
        "entries": [],
        "error": "no such directory",
        "nonce": "n1",
    });
    let listing: FileListing = read(FILE_LISTING, body.clone()).expect("the failure shape");
    assert!(listing.entries.is_empty());
    assert_eq!(listing.error.as_deref(), Some("no such directory"));
    assert_eq!(listing.truncated, None);
    assert_eq!(listing.to_body(), body);
}

#[test]
fn a_file_window_carries_the_whole_size_as_well_as_the_piece_it_read() {
    // `total` is the whole file, so the scroll rail can size itself without a
    // second round trip; `offset` and `length` are the window's own byte range,
    // snapped outward to a character boundary.
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        "path": "src/main.rs",
        "total": 4_096u64,
        "offset": 0u64,
        "length": 13u64,
        "first_line": 1u64,
        "text": "fn main() {}\n",
        "nonce": "n1",
    });
    let window: FileWindow = read(FILE_WINDOW, body.clone()).expect("the shape a read builds");
    assert_eq!(window.total, 4_096);
    assert_eq!(window.length, 13);
    assert_eq!(window.first_line, Some(1));
    assert_eq!(window.refused, None);
    assert_eq!(window.to_body(), body);
}

#[test]
fn a_file_window_the_server_did_not_count_the_lines_of_omits_the_line_number() {
    // Best effort above the line-count ceiling, where the reader shows a
    // percentage instead. Absent and not null, and not a zero either: a
    // 1-based number has no value that means "unknown".
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        "path": "vendor/bundle.js",
        "total": 8_388_608u64,
        "offset": 24_576u64,
        "length": 24_576u64,
        "text": "…",
        "nonce": "n1",
    });
    let window: FileWindow = read(FILE_WINDOW, body.clone()).expect("an uncounted window");
    assert_eq!(window.first_line, None);
    assert_eq!(
        window.to_body(),
        body,
        "an uncounted window carries no first_line key, not a null one"
    );
}

#[test]
fn a_refused_file_window_carries_the_word_instead_of_the_text() {
    // `not_text`, `unreadable` or `too_large`, set instead of the text. The
    // reason travels as a machine word the app writes a sentence from, in the
    // shape a refusal already takes elsewhere on this wire.
    for word in ["not_text", "unreadable", "too_large"] {
        let body = serde_json::json!({
            "model_id": "tunel-a1b2",
            "path": "assets/logo.png",
            "total": 204_800u64,
            "offset": 0u64,
            "length": 0u64,
            "text": "",
            "refused": word,
            "nonce": "n1",
        });
        let window: FileWindow = read(FILE_WINDOW, body.clone()).expect("the refusal shape");
        assert_eq!(window.refused.as_deref(), Some(word));
        assert!(window.text.is_empty());
        assert_eq!(window.to_body(), body);
    }
}

#[test]
fn a_found_transcript_page_reads_back() {
    // One page of a Claude Code conversation a resident started with a shell
    // command, read-only on the phone. `from` and `end` are the byte offsets of
    // the first line served and of the line after the last, `size` the file as
    // the server saw it; `too_large` counts lines stepped over and is omitted
    // when there were none.
    let body = serde_json::json!({
        "model_id": "found/tunel-a1b2/4242-987654",
        "records": [
            { "type": "user", "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] } },
            { "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": "hello" }] } },
        ],
        "from": 0u64,
        "end": 8_192u64,
        "size": 12_288u64,
        "nonce": "n1",
    });
    let page: FoundTranscript = read(FOUND_TRANSCRIPT, body.clone()).expect("a whole page");
    assert_eq!(page.model_id, "found/tunel-a1b2/4242-987654");
    assert_eq!(page.records.len(), 2);
    assert_eq!((page.from, page.end, page.size), (0, 8_192, 12_288));
    assert_eq!(page.too_large, None);
    assert_eq!(page.refused, None);
    assert_eq!(page.to_body(), body, "a page goes back out unchanged");

    let stepped = serde_json::json!({
        "model_id": "found/tunel-a1b2/4242-987654",
        "records": [],
        "from": 4_096u64,
        "end": 8_192u64,
        "size": 8_192u64,
        "too_large": 1u64,
    });
    let page: FoundTranscript = read(FOUND_TRANSCRIPT, stepped.clone()).expect("a stepped page");
    assert_eq!(page.too_large, Some(1));
    assert_eq!(page.to_body(), stepped);

    for (field, value) in [
        ("from", serde_json::json!("0")),
        ("end", serde_json::json!(null)),
        ("size", serde_json::json!(-1)),
        ("records", serde_json::json!("not-a-list")),
        ("model_id", serde_json::json!(7)),
        ("too_large", serde_json::json!(null)),
    ] {
        let mut wrong = body.clone();
        wrong[field] = value;
        refused::<FoundTranscript>(FOUND_TRANSCRIPT, wrong);
    }
}

#[test]
fn a_refused_found_transcript_carries_the_word_and_no_records() {
    // Set instead of records, one machine word per reason the app draws a
    // sentence for: `model/found-words.ts` holds the sentences.
    assert_eq!(
        FOUND_TRANSCRIPT_REFUSALS,
        [
            "no_session_id",
            "no_transcript_yet",
            "gone",
            "not_saved",
            "unreadable",
            "busy"
        ]
    );
    for word in FOUND_TRANSCRIPT_REFUSALS {
        let body = serde_json::json!({
            "model_id": "found/tunel-a1b2/4242-987654",
            "records": [],
            "from": 0u64,
            "end": 0u64,
            "size": 0u64,
            "refused": word,
            "nonce": "n1",
        });
        let page: FoundTranscript = read(FOUND_TRANSCRIPT, body.clone()).expect("a refusal");
        assert_eq!(page.refused.as_deref(), Some(*word));
        assert!(page.records.is_empty());
        assert_eq!(page.to_body(), body);
    }
    assert_eq!(FoundTranscript::KINDS, [FOUND_TRANSCRIPT]);
}

#[test]
fn a_found_models_row_round_trips_with_no_task_label() {
    // A found row says what it is through `origin`, never through
    // `native_task_label`: that field admits only `[a-z0-9_-]`, and the row's
    // label is prose the app draws for itself.
    let row: ModelRow = serde_json::from_value(serde_json::json!({
        "id": "found/tunel-a1b2/4242-987654",
        "state": "running",
        "last_activity": 1,
        "name": "isatools",
        "parent_id": "tunel-a1b2",
        "origin": "found",
        "execution_kind": "native",
        "native_state": "running",
    }))
    .expect("a found row");
    assert_eq!(row.origin, Some(ResidentOrigin::Found));
    assert_eq!(row.execution_kind, Some(ExecutionKind::Native));
    assert_eq!(row.native_state, Some(NativeState::Running));
    assert_eq!(row.native_task_label, None);
    let out = serde_json::to_value(&row).unwrap();
    assert_eq!(out["origin"], "found");
    assert!(out.get("native_task_label").is_none(), "{out}");
    let back: ModelRow = serde_json::from_value(out).unwrap();
    assert_eq!(back, row);
}

#[test]
fn a_preview_ready_names_the_token_the_app_will_frame() {
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        "token": "6f1c2d3e4f5a6b7c",
        "kind": "pdf",
        "nonce": "n1",
    });
    let ready: PreviewReady =
        read(PREVIEW_READY, body.clone()).expect("the shape a preview builds");
    assert_eq!(ready.token, "6f1c2d3e4f5a6b7c");
    assert_eq!(ready.kind, "pdf");
    assert_eq!(ready.to_body(), body);
}

/// A preview is a PDF and nothing else. A body naming any other kind — the
/// page kind an earlier server sent included — is refused, so nothing
/// downstream is handed a token for a document no route serves. The app's
/// parser refuses the same bodies, and the conformance vectors hold the two
/// together.
#[test]
fn a_preview_ready_of_kind_html_is_refused() {
    for kind in ["html", "txt", "PDF"] {
        assert!(
            matches!(
                refused::<PreviewReady>(
                    PREVIEW_READY,
                    serde_json::json!({ "model_id": "m1", "token": "t1", "kind": kind }),
                ),
                PayloadError::Invalid { field: "kind", .. }
            ),
            "{kind}"
        );
    }
    let pdf: PreviewReady = read(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": "t1", "kind": "pdf" }),
    )
    .expect("the one kind there is");
    assert_eq!(pdf.kind, "pdf");
    // What an earlier server wrote beside the page kind is an unknown field
    // now, and unknown fields are tolerated on this surface.
    read::<PreviewReady>(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": "t1", "kind": "pdf", "scripts": false }),
    )
    .expect("a surplus field is not a fault");
}

#[test]
fn a_heartbeat_carries_its_clock() {
    let body = serde_json::json!({ "t": 1_700_000_000_000u64 });
    let beat: Heartbeat = read(HEARTBEAT, body.clone()).expect("the shape `beat` builds");
    assert_eq!(beat.t, 1_700_000_000_000);
    assert_eq!(beat.to_body(), body);
}

#[test]
fn an_activity_map_carries_a_row_per_resident() {
    // `models_body` omits `reason` where there is nothing to explain, and
    // `with_pending_approval_counts` adds `pending_approvals` only to the rows
    // that have one — so within one map some rows carry each field and some do
    // not, and both readings have to work.
    let body = serde_json::json!({ "models": [
        {
            "id": "tunel-a1b2",
            // Kebab-case: the lifecycle's own wire words, not the snake_case
            // of the `tunel` record subtypes.
            "state": "handed-off",
            "last_activity": 1_700_000_000_000u64,
            "dir": "/srv/work/a",
            "created_at": 1_699_000_000_000u64,
            "reason": "the operator picked it up",
        },
        {
            "id": "tunel-c3d4",
            "state": "running",
            "last_activity": 1_700_000_000_001u64,
            "dir": "/srv/work/b",
            "created_at": 1_699_000_000_001u64,
            "pending_approvals": 2,
        },
    ]});
    let map: Activity = read(MODELS, body.clone()).expect("the shape `models_body` builds");
    assert_eq!(map.models.len(), 2);
    assert_eq!(map.models[0].state, "handed-off");
    assert_eq!(
        map.models[0].reason.as_deref(),
        Some("the operator picked it up")
    );
    assert_eq!(map.models[0].pending_approvals, None);
    assert_eq!(map.models[1].reason, None);
    assert_eq!(map.models[1].pending_approvals, Some(2));
    assert_eq!(map.to_body(), body);
}

#[test]
fn a_resident_exit_carries_a_code_or_says_there_was_none() {
    let coded = serde_json::json!({ "model_id": "m1", "code": 1 });
    let exit: ResidentExited = read(RESIDENT_EXITED, coded.clone()).expect("the daemon's shape");
    assert_eq!(exit.code, Some(1));
    assert_eq!(exit.to_body(), coded);

    // The shim path reports no code at all, as an explicit null. A type that
    // required a number here would refuse every resident that ended by its
    // connection closing, which is most of them.
    let uncoded = serde_json::json!({ "model_id": "m1", "code": serde_json::Value::Null });
    let exit: ResidentExited = read(RESIDENT_EXITED, uncoded.clone()).expect("the shim's shape");
    assert_eq!(exit.code, None);
    assert_eq!(
        exit.to_body(),
        uncoded,
        "the null is the shape, not an omission"
    );
}

#[test]
fn an_approval_ack_names_the_request_it_answers() {
    let body = serde_json::json!({
        "model_id": "m1", "request_id": "r1", "nonce": "n1", "result": "resolved"
    });
    let ack: ApprovalAck = read(APPROVAL_ACK, body.clone()).expect("the shape the daemon builds");
    assert_eq!(ack.request_id, "r1");
    assert_eq!(ack.result, "resolved");
    assert_eq!(ack.to_body(), body);
}

#[test]
fn a_refusal_carries_the_two_machine_words_the_app_writes_a_sentence_from() {
    // The literal `publish_homeless_refusal` builds: a command the boundary
    // turned away that had no session to be recorded against.
    let body = serde_json::json!({ "command": "launch", "because": "missing_field" });
    let refusal: Refused = read(REFUSED, body.clone()).expect("the shape the daemon publishes");
    assert_eq!(refusal.command, "launch");
    assert_eq!(refusal.because, "missing_field");
    assert_eq!(refusal.to_body(), body);
}

#[test]
fn a_refusal_is_minted_from_the_closed_sets_and_not_from_free_text() {
    // The two words are the ones a refusal already travels the internal link
    // as. Building the body from them rather than from strings is what keeps a
    // sender's own bytes — an unknown field's name is the sender's text
    // verbatim — out of a record the operator reads.
    assert_eq!(
        Refused::new(RefusedCommand::Launch, RefusalReason::MissingField).to_body(),
        serde_json::json!({ "command": "launch", "because": "missing_field" }),
    );
    assert_eq!(
        Refused::new(
            RefusedCommand::ApprovalResponse,
            RefusalReason::UnknownField
        )
        .to_body(),
        serde_json::json!({ "command": "approval_response", "because": "unknown_field" }),
    );
}

#[test]
fn a_refusal_that_cannot_say_which_command_or_why_is_refused() {
    // Both are required, for the reason a nonce is: a refusal that names no
    // command, or gives no reason, is a line on the operator's list that says
    // nothing — and a refusal nobody can read is the state the record exists
    // to end. The client's own parser requires both, and this is the side
    // that writes them.
    refused::<Refused>(REFUSED, serde_json::json!({ "because": "missing_field" }));
    refused::<Refused>(REFUSED, serde_json::json!({ "command": "launch" }));
    refused::<Refused>(
        REFUSED,
        serde_json::json!({ "command": 7, "because": "missing_field" }),
    );
    refused::<Refused>(
        REFUSED,
        serde_json::json!({ "command": "launch", "because": ["missing_field"] }),
    );
}

#[test]
fn a_refusal_word_this_reader_does_not_know_is_still_a_refusal() {
    // Open strings rather than the closed enums they are minted from, for the
    // reason a row's `state` is open: a word this reader does not have is a
    // newer server, and refusing the whole record over it would leave the
    // operator with nothing at all where the point of the record is that they
    // are told. Which words have a sentence is decided where the sentences
    // live, on the phone.
    let body = serde_json::json!({ "command": "teleport", "because": "whimsy" });
    let refusal: Refused = read(REFUSED, body.clone()).expect("a word from a later server");
    assert_eq!(refusal.command, "teleport");
    assert_eq!(refusal.to_body(), body);
}

#[test]
fn notify_state_carries_the_sessions_one_device_asked_about() {
    let body = serde_json::json!({ "models": ["tunel-a1b2", "tunel-c3d4"] });
    let state: NotifyState = read(NOTIFY_STATE, body.clone()).expect("the shape `tunneld` builds");
    assert_eq!(state.models, ["tunel-a1b2", "tunel-c3d4"]);
    assert_eq!(state.to_body(), body);
}

// ------------------------------------------- present, and the wrong type

#[test]
fn a_correlation_token_of_the_wrong_type_is_refused() {
    // The nonce is what an ack is matched against. A number here used to
    // survive the read and match nothing, so the tap that asked was left
    // waiting on an answer that had already arrived.
    refused::<CommandAck>(
        STOP_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": 1, "result": "stopped" }),
    );
    refused::<ApprovalAck>(
        APPROVAL_ACK,
        serde_json::json!({ "model_id": "m1", "request_id": 1, "nonce": "n1", "result": "ok" }),
    );
}

#[test]
fn a_delivery_flag_that_is_not_a_boolean_is_refused() {
    // `"false"` is the exact shape of this round's `notify` defect from the
    // other direction: a string that is not a boolean, read through a default
    // that turns it into the wrong answer rather than into a refusal.
    refused::<ChatAck>(
        CHAT_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "n1", "delivered": "false" }),
    );
}

#[test]
fn a_listing_whose_entries_are_not_a_list_is_refused() {
    // `?? []` only fires on a missing field, so a string here reached code
    // that expected an array.
    refused::<Listing>(
        LISTING,
        serde_json::json!({ "path": "/a", "parent": serde_json::Value::Null, "entries": "b" }),
    );
}

#[test]
fn a_listing_entry_missing_a_field_refuses_the_whole_listing() {
    // Not carried through with a gap in it: a half-read entry is what renders
    // "undefined sessions running" on a row.
    // One case per field, because a single exemplar missing one of the three
    // says nothing about the other two.
    for entry in [
        serde_json::json!({ "sessions": 0, "modified": 1 }),
        serde_json::json!({ "name": "b", "modified": 1 }),
        serde_json::json!({ "name": "b", "sessions": 0 }),
        serde_json::json!({ "name": "b", "sessions": "0", "modified": 1 }),
        serde_json::json!({ "name": 3, "sessions": 0, "modified": 1 }),
        serde_json::json!({ "name": "b", "sessions": 0, "modified": "yesterday" }),
    ] {
        refused::<Listing>(
            LISTING,
            serde_json::json!({
                "path": "/a", "parent": serde_json::Value::Null, "entries": [entry],
            }),
        );
    }
}

#[test]
fn a_file_entry_read_with_a_gap_in_it_refuses_the_whole_file_listing() {
    // The same rule the launch picker's entries are held to, and for the same
    // reason: a row that says a file is `undefined` bytes is worse than a
    // listing the operator is told failed. One case per field, because a single
    // exemplar missing one of the four says nothing about the other three.
    for entry in [
        serde_json::json!({ "kind": "file", "size": 1, "modified": 1 }),
        serde_json::json!({ "name": "a", "size": 1, "modified": 1 }),
        serde_json::json!({ "name": "a", "kind": "file", "modified": 1 }),
        serde_json::json!({ "name": "a", "kind": "file", "size": 1 }),
        serde_json::json!({ "name": 3, "kind": "file", "size": 1, "modified": 1 }),
        serde_json::json!({ "name": "a", "kind": 3, "size": 1, "modified": 1 }),
        serde_json::json!({ "name": "a", "kind": "file", "size": "1", "modified": 1 }),
        serde_json::json!({ "name": "a", "kind": "file", "size": 1, "modified": "yesterday" }),
    ] {
        refused::<FileListing>(
            FILE_LISTING,
            serde_json::json!({ "model_id": "m1", "path": "src", "entries": [entry] }),
        );
    }
}

#[test]
fn a_file_windows_measurements_are_numbers_or_the_window_is_refused() {
    // The rail positions itself from these three and the reader draws a line
    // number from the fourth. A string read through a default here is the exact
    // shape of the defects this module exists for — the window would render at
    // the wrong place in a file with nothing observably breaking.
    let whole = serde_json::json!({
        "model_id": "m1", "path": "a.txt", "total": 12u64, "offset": 0u64, "length": 12u64,
        "first_line": 1u64, "text": "hello world\n",
    });
    for field in ["total", "offset", "length", "first_line"] {
        let mut body = whole.clone();
        body[field] = serde_json::json!("12");
        refused::<FileWindow>(FILE_WINDOW, body);
    }
    let mut body = whole.clone();
    body["text"] = serde_json::json!(12);
    refused::<FileWindow>(FILE_WINDOW, body);
    let mut body = whole;
    body["refused"] = serde_json::json!(["not_text"]);
    refused::<FileWindow>(FILE_WINDOW, body);
}

#[test]
fn a_file_listing_whose_entries_are_not_a_list_is_refused() {
    refused::<FileListing>(
        FILE_LISTING,
        serde_json::json!({ "model_id": "m1", "path": "src", "entries": "main.rs" }),
    );
    refused::<FileListing>(
        FILE_LISTING,
        serde_json::json!({ "model_id": "m1", "path": "src", "entries": [], "truncated": "3" }),
    );
}

#[test]
fn a_preview_that_cannot_say_which_token_is_refused() {
    // Both are required, unlike almost everything else here: the token *is* the
    // capability the app is about to fetch, and the kind is what says the
    // answer is the one document a preview can be. A preview_ready that names
    // neither is a URL the app cannot build.
    refused::<PreviewReady>(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "kind": "pdf", "nonce": "n1" }),
    );
    refused::<PreviewReady>(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": "t1", "nonce": "n1" }),
    );
    refused::<PreviewReady>(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": 7, "kind": "pdf" }),
    );
    // Empty rather than absent, and a different fault: a token that redeems
    // nothing is not a token the reader may go and spend.
    assert!(matches!(
        refused::<PreviewReady>(
            PREVIEW_READY,
            serde_json::json!({ "model_id": "m1", "token": "", "kind": "pdf" })
        ),
        PayloadError::Empty { field: "token" }
    ));
}

#[test]
fn an_activity_row_missing_what_names_it_refuses_the_whole_map() {
    // This body is the session list. A row with no id or no state is a row the
    // view cannot draw, and half a map is worse than none.
    for row in [
        serde_json::json!({ "state": "running", "last_activity": 1 }),
        serde_json::json!({ "id": "m1", "last_activity": 1 }),
        serde_json::json!({ "id": "m1", "state": "running" }),
        serde_json::json!({ "id": "m1", "state": 3, "last_activity": 1 }),
        serde_json::json!({ "id": "m1", "state": "running", "last_activity": "now" }),
    ] {
        refused::<Activity>(MODELS, serde_json::json!({ "models": [row] }));
    }
}

#[test]
fn an_activity_map_that_is_not_a_list_of_rows_is_refused() {
    refused::<Activity>(MODELS, serde_json::json!({ "models": "none" }));
    refused::<Activity>(MODELS, serde_json::json!({}));
}

#[test]
fn notify_state_that_is_not_a_list_of_session_ids_is_refused() {
    refused::<NotifyState>(NOTIFY_STATE, serde_json::json!({ "models": "tunel-a1b2" }));
    refused::<NotifyState>(NOTIFY_STATE, serde_json::json!({ "models": [1, 2] }));
}

#[test]
fn a_heartbeat_with_no_clock_is_refused() {
    // The one field that *is* the payload. Leniency exists for a server that
    // predates a field; nothing predates this one.
    refused::<Heartbeat>(HEARTBEAT, serde_json::json!({}));
    refused::<Heartbeat>(HEARTBEAT, serde_json::json!({ "t": "now" }));
}

#[test]
fn a_correlation_token_that_correlates_with_nothing_is_refused() {
    // Empty rather than absent: the reader can tell the two apart, and an
    // empty nonce is a token that matches every pending entry or none,
    // depending on how it is looked up. Neither is an answer.
    refused::<CommandAck>(
        STOP_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "", "result": "stopped" }),
    );
    refused::<ApprovalAck>(
        APPROVAL_ACK,
        serde_json::json!({ "model_id": "m1", "request_id": "", "nonce": "n1", "result": "ok" }),
    );
    refused::<LaunchAck>(
        LAUNCH_ACK,
        serde_json::json!({ "nonce": "", "result": "started" }),
    );
}

#[test]
fn a_correlation_token_that_is_absent_altogether_is_refused_as_a_missing_field() {
    // The same refusal from the other side, and the one the leniency rule
    // would otherwise swallow: absence is tolerated everywhere except where
    // the field exists solely to be matched against something.
    //
    // Refused as `Malformed` and not as `Empty`, which is the point of
    // asserting the variant: absent and empty are different faults, and a
    // reader that reported them identically would be one that had defaulted
    // the field and then noticed the default — the exact move this round
    // exists to remove. `serde` names the missing field; nothing else can.
    let cases: Vec<PayloadError> = vec![
        refused::<CommandAck>(
            STOP_ACK,
            serde_json::json!({ "model_id": "m1", "result": "stopped" }),
        ),
        refused::<ChatAck>(
            CHAT_ACK,
            serde_json::json!({ "model_id": "m1", "delivered": true }),
        ),
        refused::<LaunchAck>(LAUNCH_ACK, serde_json::json!({ "result": "started" })),
        refused::<ApprovalAck>(
            APPROVAL_ACK,
            serde_json::json!({ "model_id": "m1", "nonce": "n1", "result": "ok" }),
        ),
        refused::<ApprovalAck>(
            APPROVAL_ACK,
            serde_json::json!({ "model_id": "m1", "request_id": "r1", "result": "ok" }),
        ),
    ];
    for err in cases {
        assert!(
            matches!(err, PayloadError::Malformed { .. }),
            "an absent token is a missing field, not an empty one: {err:?}"
        );
    }
}

#[test]
fn an_empty_token_is_refused_as_an_empty_one() {
    assert!(matches!(
        refused::<CommandAck>(
            STOP_ACK,
            serde_json::json!({ "model_id": "m1", "nonce": "", "result": "stopped" })
        ),
        PayloadError::Empty { field: "nonce" }
    ));
    assert!(matches!(
        refused::<ApprovalAck>(
            APPROVAL_ACK,
            serde_json::json!({ "model_id": "m1", "request_id": "", "nonce": "n1", "result": "ok" })
        ),
        PayloadError::Empty {
            field: "request_id"
        }
    ));
}

#[test]
fn a_resident_exit_names_its_session_but_is_not_refused_for_omitting_it() {
    // The envelope names the session too, so the copy in the body is a
    // convenience rather than the thing the record is filed under — which puts
    // it under the ordinary leniency rule and not under the one that makes an
    // ack's nonce required. A session id of some *other type* still names
    // nothing and is refused.
    let exit: ResidentExited =
        read(RESIDENT_EXITED, serde_json::json!({ "code": 0 })).expect("the envelope names it too");
    assert_eq!(exit.model_id, "");
    refused::<ResidentExited>(
        RESIDENT_EXITED,
        serde_json::json!({ "model_id": 1, "code": 0 }),
    );
}

// --------------------------------------------------------------- null

#[test]
fn a_null_where_the_server_never_sends_one_is_refused() {
    // Null is not absence. Every one of these fields is either always sent or
    // omitted entirely, so a null in it is a sender this server does not
    // understand rather than an older one.
    refused::<CommandAck>(
        STOP_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "n1", "result": serde_json::Value::Null }),
    );
    refused::<LaunchAck>(
        LAUNCH_ACK,
        serde_json::json!({ "nonce": "n1", "result": "started", "model_id": serde_json::Value::Null }),
    );
    refused::<Listing>(
        LISTING,
        serde_json::json!({
            "path": "/a", "parent": serde_json::Value::Null, "entries": [],
            "root": serde_json::Value::Null,
        }),
    );
    refused::<Activity>(
        MODELS,
        serde_json::json!({ "models": [{
            "id": "m1", "state": "running", "last_activity": 1,
            "reason": serde_json::Value::Null,
        }]}),
    );
    // The file bodies add no place a null is meaningful: every optional one of
    // them is a fact the server has or omits — how many entries it dropped,
    // which line a window starts at, why it refused — and none has a state that
    // a null would say.
    for field in ["truncated", "error", "nonce"] {
        let mut body = serde_json::json!({ "model_id": "m1", "path": "src", "entries": [] });
        body[field] = serde_json::Value::Null;
        refused::<FileListing>(FILE_LISTING, body);
    }
    for field in ["first_line", "refused", "nonce", "text"] {
        let mut body = serde_json::json!({
            "model_id": "m1", "path": "a.txt", "total": 1u64, "offset": 0u64, "length": 1u64,
            "text": "x",
        });
        body[field] = serde_json::Value::Null;
        refused::<FileWindow>(FILE_WINDOW, body);
    }
    refused::<PreviewReady>(
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": "t1", "kind": "pdf", "nonce": serde_json::Value::Null }),
    );
}

#[test]
fn a_null_is_accepted_at_the_three_places_the_server_sends_one() {
    // Asserted together so that the list cannot quietly grow: these three are
    // the whole set, and each is a construction site that writes an explicit
    // null rather than omitting the key.
    let listing: Listing = read(
        LISTING,
        serde_json::json!({ "path": "/", "parent": serde_json::Value::Null, "entries": [] }),
    )
    .expect("the root directory has no parent");
    assert_eq!(listing.parent, None);

    let ack: ChatAck = read(
        CHAT_ACK,
        serde_json::json!({
            "model_id": "m1", "nonce": "n1", "delivered": true,
            "reason": serde_json::Value::Null,
        }),
    )
    .expect("a delivered chat has no reason to give");
    assert_eq!(ack.reason, None);

    let exit: ResidentExited = read(
        RESIDENT_EXITED,
        serde_json::json!({ "model_id": "m1", "code": serde_json::Value::Null }),
    )
    .expect("a resident whose connection closed reported no code");
    assert_eq!(exit.code, None);
}

// --------------------------------------------------------- what must not move

#[test]
fn an_unknown_field_is_tolerated_on_every_kind() {
    // The envelope's own leniency, extended to the bodies: this is what makes
    // an additive protocol change possible without a version bump, and under
    // the operator's decision every bump is a phone that shows nothing until
    // it is force-closed. Only a *signed* payload is closed, and none of these
    // is signed.
    let mut checked = 0;
    macro_rules! tolerated {
        ($ty:ty, $kind:expr, $body:expr) => {{
            let mut body = $body;
            body["a_field_from_a_later_server"] = serde_json::json!("x");
            read::<$ty>($kind, body).expect("an unknown field must not refuse a body");
            checked += 1;
        }};
    }
    tolerated!(
        CommandAck,
        STOP_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "n1", "result": "stopped" })
    );
    tolerated!(
        ForgetManyAck,
        FORGET_MANY_ACK,
        serde_json::json!({ "nonce": "n1", "results": [] })
    );
    tolerated!(
        ChatAck,
        CHAT_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "n1", "delivered": true })
    );
    tolerated!(
        LaunchAck,
        LAUNCH_ACK,
        serde_json::json!({ "nonce": "n1", "result": "started" })
    );
    tolerated!(
        Listing,
        LISTING,
        serde_json::json!({ "path": "/a", "parent": serde_json::Value::Null, "entries": [] })
    );
    tolerated!(Heartbeat, HEARTBEAT, serde_json::json!({ "t": 1 }));
    tolerated!(Activity, MODELS, serde_json::json!({ "models": [] }));
    tolerated!(
        ResidentExited,
        RESIDENT_EXITED,
        serde_json::json!({ "model_id": "m1", "code": 0 })
    );
    tolerated!(
        ApprovalAck,
        APPROVAL_ACK,
        serde_json::json!({ "model_id": "m1", "request_id": "r1", "nonce": "n1", "result": "ok" })
    );
    tolerated!(
        NotifyState,
        NOTIFY_STATE,
        serde_json::json!({ "models": [] })
    );
    tolerated!(
        Refused,
        REFUSED,
        serde_json::json!({ "command": "launch", "because": "missing_field" })
    );
    tolerated!(
        FileListing,
        FILE_LISTING,
        serde_json::json!({ "model_id": "m1", "path": "src", "entries": [] })
    );
    tolerated!(
        FileWindow,
        FILE_WINDOW,
        serde_json::json!({
            "model_id": "m1", "path": "a.txt", "total": 1u64, "offset": 0u64, "length": 1u64,
            "text": "x",
        })
    );
    tolerated!(
        PreviewReady,
        PREVIEW_READY,
        serde_json::json!({ "model_id": "m1", "token": "t1", "kind": "pdf" })
    );
    assert_eq!(
        checked, 14,
        "every kind carries the leniency, not a sample of them"
    );
}

#[test]
fn a_field_an_older_server_would_not_send_may_be_absent() {
    // The other half of leniency: a reader must survive a body that predates a
    // field. Each of these is a field this server always sends today and did
    // not always send.
    let ack: CommandAck = read(STOP_ACK, serde_json::json!({ "nonce": "n1" }))
        .expect("model_id and result may be absent");
    assert_eq!(ack.model_id, "");
    assert_eq!(ack.result, "");

    let listing: Listing = read(LISTING, serde_json::json!({}))
        .expect("every listing field but the entries themselves may be absent");
    assert_eq!(listing.path, "");
    assert_eq!(listing.parent, None);
    assert!(listing.entries.is_empty());

    let map: Activity = read(
        MODELS,
        serde_json::json!({ "models": [{ "id": "m1", "state": "running", "last_activity": 1 }] }),
    )
    .expect("dir and created_at may be absent");
    assert_eq!(map.models[0].dir, "");
    assert_eq!(map.models[0].created_at, 0);

    let state: NotifyState =
        read(NOTIFY_STATE, serde_json::json!({})).expect("a device with nothing turned on");
    assert!(state.models.is_empty());

    // A window whose optional fields are all absent: the line number the server
    // did not count, the refusal it did not make, and the browse token a device
    // that sent none gets none back for. `total`, `offset` and `length` are
    // present because they are *not* optional — see the next test, which is
    // where that is pinned.
    let window: FileWindow = read(
        FILE_WINDOW,
        serde_json::json!({
            "model_id": "m1", "path": "a.txt", "text": "x",
            "total": 1, "offset": 0, "length": 1
        }),
    )
    .expect("an absent optional is not a fault");
    assert_eq!(window.first_line, None);
    assert_eq!(window.refused, None);
    assert_eq!(window.nonce, None);
}

#[test]
fn a_window_that_cannot_say_where_it_starts_is_refused_rather_than_placed_at_zero() {
    // The one place in this module where leniency is deliberately withheld, and
    // the reason is that zero is a *legitimate* value here rather than an
    // absence: offset 0 is the top of the file. A defaulted `offset` is
    // therefore indistinguishable from a real one, so a reader handed a body
    // without it would draw the middle of a file as its opening lines, put the
    // rail at the top, and be wrong about it with nothing observably breaking —
    // which is the exact shape of the three live defects the typed boundary was
    // built to end.
    //
    // `total` and `length` go with it: the first sizes the rail, the second is
    // what the reader adds to the offset to ask for the next window, so a
    // defaulted zero there is not a short window but a rail that cannot
    // advance.
    //
    // Mutation-checked: putting `#[serde(default)]` back on any of the three
    // makes the matching case below pass, and this test is the only thing that
    // notices.
    for missing in ["total", "offset", "length"] {
        let mut body = serde_json::json!({
            "model_id": "m1", "path": "a.txt", "text": "x",
            "total": 12, "offset": 4, "length": 1
        });
        body.as_object_mut().expect("an object").remove(missing);
        let err = read::<FileWindow>(FILE_WINDOW, body).expect_err(&format!(
            "a window with no {missing} must be refused, not defaulted"
        ));
        assert!(
            matches!(err, PayloadError::Malformed { .. }),
            "a missing {missing} is a malformed body, not some other fault: {err}"
        );
    }
}

// ------------------------------------------------- the envelope around a body

#[test]
fn one_piece_of_a_split_record_is_not_a_body() {
    // A record too large for one frame arrives as several frames sharing its
    // sequence, each carrying `{"chunk": …}` and told apart by `part`. These
    // types are applied *above* rejoin only; a reader that reached one below
    // it would refuse a large record it is supposed to deliver, and the
    // symptom is the old one — readable after reopening the session and never
    // live. Refusing a piece by name is what makes that a loud failure rather
    // than a puzzling one.
    let mut piece = frame_of(LISTING, serde_json::json!({ "chunk": "{\"path\":\"/a\"" }));
    piece.part = Some(0);
    piece.parts = Some(2);
    assert!(matches!(
        Listing::from_frame(&piece),
        Err(PayloadError::Piece { .. })
    ));
}

#[test]
fn a_body_is_not_read_out_of_a_frame_of_another_kind() {
    // A listing carries a nonce of its own, so without this check a listing
    // would read cleanly as an ack and be matched against a browse's token.
    let listing = serde_json::json!({ "path": "/a", "parent": serde_json::Value::Null, "entries": [], "nonce": "n1" });
    assert!(matches!(
        CommandAck::from_frame(&frame_of(LISTING, listing)),
        Err(PayloadError::WrongKind { .. })
    ));
}

#[test]
fn a_frame_with_no_body_at_all_is_refused() {
    let mut empty = frame_of(HEARTBEAT, serde_json::json!({}));
    empty.body = None;
    assert!(matches!(
        Heartbeat::from_frame(&empty),
        Err(PayloadError::NoBody { .. })
    ));
}

#[test]
fn every_kind_this_round_types_has_exactly_one_owner() {
    // The kinds are declared once, here, so that a second task porting a
    // construction site cannot invent a spelling. `stop_ack`, `resume_ack` and
    // `forget_ack` share one shape and are the only kinds that do.
    assert_eq!(CommandAck::KINDS, [STOP_ACK, RESUME_ACK, FORGET_ACK]);
    assert_eq!(ForgetManyAck::KINDS, [FORGET_MANY_ACK]);
    assert_eq!(ChatAck::KINDS, [CHAT_ACK]);
    assert_eq!(LaunchAck::KINDS, [LAUNCH_ACK]);
    assert_eq!(Listing::KINDS, [LISTING]);
    assert_eq!(Heartbeat::KINDS, [HEARTBEAT]);
    assert_eq!(Activity::KINDS, [MODELS]);
    assert_eq!(ResidentExited::KINDS, [RESIDENT_EXITED]);
    assert_eq!(ApprovalAck::KINDS, [APPROVAL_ACK]);
    assert_eq!(NotifyState::KINDS, [NOTIFY_STATE]);
    assert_eq!(Refused::KINDS, [REFUSED]);
    assert_eq!(FileListing::KINDS, [FILE_LISTING]);
    assert_eq!(FileWindow::KINDS, [FILE_WINDOW]);
    assert_eq!(PreviewReady::KINDS, [PREVIEW_READY]);
}

#[test]
fn a_body_can_be_built_without_a_frame_to_put_it_in() {
    // The construction sites build a body and hand it to `frame(…)`, so the
    // type has to be usable that way round too — otherwise every ported
    // handler grows a frame it does not want in order to serialize one.
    let entry = Entry {
        name: "b".into(),
        sessions: 2,
        modified: 5,
    };
    let listing = Listing {
        path: "/a".into(),
        parent: Some("/".into()),
        root: Some("/".into()),
        here_sessions: Some(1),
        entries: vec![entry],
        error: None,
        nonce: None,
    };
    assert_eq!(
        listing.to_body(),
        serde_json::json!({
            "path": "/a", "parent": "/", "root": "/", "here_sessions": 1,
            "entries": [{ "name": "b", "sessions": 2, "modified": 5 }],
        })
    );
    let row = ModelRow {
        id: "m1".into(),
        state: "running".into(),
        last_activity: 3,
        dir: "/a".into(),
        created_at: 2,
        name: None,
        workspace_id: None,
        workspace_label: None,
        parent_id: None,
        origin: None,
        capabilities: None,
        execution_kind: None,
        execution_owner_id: None,
        authority_owner_id: None,
        execution_scope: None,
        native_state: None,
        native_task_label: None,
        native_generation: None,
        native_capabilities: None,
        reason: None,
        pending_approvals: None,
        harness: Harness::ClaudeCode,
        context_pct: None,
        context_used: None,
        context_window: None,
        context_threshold_pct: None,
        harness_model: None,
        harness_models: None,
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    };
    assert_eq!(
        Activity {
            models: vec![row],
            warnings: vec![]
        }
        .to_body(),
        serde_json::json!({ "models": [
            { "id": "m1", "state": "running", "last_activity": 3, "dir": "/a", "created_at": 2 }
        ]})
    );
    let listing = FileListing {
        model_id: "m1".into(),
        native: None,
        path: "src".into(),
        entries: vec![FileEntry {
            name: "main.rs".into(),
            kind: "file".into(),
            size: 128,
            modified: 5,
        }],
        truncated: None,
        error: None,
        nonce: Some("n1".into()),
    };
    assert_eq!(
        listing.to_body(),
        serde_json::json!({
            "model_id": "m1", "path": "src", "nonce": "n1",
            "entries": [{ "name": "main.rs", "kind": "file", "size": 128, "modified": 5 }],
        }),
        "a listing that capped nothing and failed at nothing carries neither key",
    );
    let window = FileWindow {
        model_id: "m1".into(),
        native: None,
        path: "a.txt".into(),
        total: 12,
        offset: 0,
        length: 12,
        first_line: None,
        text: "hello world\n".into(),
        refused: None,
        nonce: None,
    };
    assert_eq!(
        window.to_body(),
        serde_json::json!({
            "model_id": "m1", "path": "a.txt", "total": 12, "offset": 0, "length": 12,
            "text": "hello world\n",
        }),
        "an uncounted, unrefused window writes neither key, not two nulls",
    );
    let ready = PreviewReady {
        model_id: "m1".into(),
        native: None,
        token: "t1".into(),
        kind: "pdf".into(),
        nonce: None,
    };
    assert_eq!(
        ready.to_body(),
        serde_json::json!({ "model_id": "m1", "token": "t1", "kind": "pdf" }),
    );
}

// ---------------------------------------------------------------------------
// A row that can report how full its context is.
//
// Four fields, all optional, all omitted when absent. The map is published only
// when its bytes change, so a field written on every row would rewrite every
// row whenever any one of them moved.

#[test]
fn a_row_that_reports_no_context_stays_the_bytes_it_is_today() {
    let row = ModelRow {
        id: "m".into(),
        state: "running".into(),
        last_activity: 1,
        dir: "/d".into(),
        created_at: 0,
        name: None,
        workspace_id: None,
        workspace_label: None,
        parent_id: None,
        origin: None,
        capabilities: None,
        execution_kind: None,
        execution_owner_id: None,
        authority_owner_id: None,
        execution_scope: None,
        native_state: None,
        native_task_label: None,
        native_generation: None,
        native_capabilities: None,
        reason: None,
        pending_approvals: None,
        harness: Harness::ClaudeCode,
        context_pct: None,
        context_used: None,
        context_window: None,
        context_threshold_pct: None,
        harness_model: None,
        harness_models: None,
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    };
    let body = serde_json::to_string(&row).unwrap();
    assert!(
        !body.contains("context"),
        "an absent reading reached the wire: {body}"
    );
}

#[test]
fn absent_resident_activity_additions_are_omitted_and_legacy_rows_still_parse() {
    let body = serde_json::json!({
        "id": "m", "state": "running", "last_activity": 1
    });
    let row: ModelRow = serde_json::from_value(body.clone()).expect("legacy activity row");
    assert_eq!(row.name, None);
    assert_eq!(row.workspace_id, None);
    assert_eq!(row.workspace_label, None);
    assert_eq!(row.parent_id, None);
    assert_eq!(row.origin, None);
    assert_eq!(row.capabilities, None);
    let encoded = serde_json::to_value(row).unwrap();
    for key in [
        "name",
        "workspace_id",
        "workspace_label",
        "parent_id",
        "origin",
        "capabilities",
    ] {
        assert!(
            encoded.get(key).is_none(),
            "absent {key} was serialized: {encoded}"
        );
    }
}

#[test]
fn resident_activity_additions_round_trip_and_reject_present_wrong_types() {
    let body = serde_json::json!({
        "id": "m", "state": "running", "last_activity": 1, "dir": "", "created_at": 0,
        "name": "Coordinator", "workspace_id": "ws-123", "workspace_label": "repo",
        "parent_id": "parent", "origin": "tunel-spawned",
        "capabilities": { "coordinator": true, "can_spawn": false }
    });
    let row: ModelRow = serde_json::from_value(body.clone()).expect("typed activity additions");
    assert_eq!(row.name.as_deref(), Some("Coordinator"));
    assert_eq!(row.origin, Some(ResidentOrigin::TunelSpawned));
    assert_eq!(
        row.capabilities,
        Some(ResidentCapabilities {
            coordinator: true,
            can_spawn: false,
        })
    );
    assert_eq!(serde_json::to_value(row).unwrap(), body);

    for (field, value) in [
        ("name", serde_json::json!(false)),
        ("workspace_id", serde_json::json!(false)),
        ("workspace_label", serde_json::json!(false)),
        ("parent_id", serde_json::json!(false)),
        ("origin", serde_json::json!("unknown")),
        ("capabilities", serde_json::json!(false)),
    ] {
        let mut malformed = serde_json::json!({
            "id": "m", "state": "running", "last_activity": 1
        });
        malformed[field] = value;
        assert!(
            serde_json::from_value::<ModelRow>(malformed).is_err(),
            "accepted {field}"
        );
    }
}

#[test]
fn a_context_reading_survives_a_round_trip_whole() {
    let row = ModelRow {
        id: "m".into(),
        state: "running".into(),
        last_activity: 1,
        dir: "/d".into(),
        created_at: 0,
        name: None,
        workspace_id: None,
        workspace_label: None,
        parent_id: None,
        origin: None,
        capabilities: None,
        execution_kind: None,
        execution_owner_id: None,
        authority_owner_id: None,
        execution_scope: None,
        native_state: None,
        native_task_label: None,
        native_generation: None,
        native_capabilities: None,
        reason: None,
        pending_approvals: None,
        harness: Harness::ClaudeCode,
        context_pct: Some(62),
        context_used: Some(124_000),
        context_window: Some(200_000),
        context_threshold_pct: Some(97),
        harness_model: None,
        harness_models: None,
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    };
    let back: ModelRow = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
    assert_eq!(back, row);
}

#[test]
fn a_percentage_far_over_a_hundred_is_read_rather_than_refusing_the_whole_map() {
    // The harness documents its own figure as "0-100+", and this field is a
    // `u16` because of it.
    //
    // The value is 300 deliberately. A `u8` holds 140, so a test at 140 passes
    // under the narrower type and pins nothing — that was the first draft of
    // this test and mutating the type is what exposed it. Past 255 serde does
    // not wrap, it errors, and because a malformed row refuses the entire
    // activity map the operator would lose every session from the list rather
    // than one number from one row.
    let row: ModelRow =
        serde_json::from_str(r#"{"id":"m","state":"running","last_activity":1,"context_pct":300}"#)
            .unwrap();
    assert_eq!(row.context_pct, Some(300));
}

#[test]
fn a_harness_that_gave_no_window_is_told_apart_from_one_that_never_reported() {
    // Two dash states with two different sentences behind them. If the wire
    // cannot tell them apart the app has to explain both with one sentence, and
    // whichever it picks is wrong half the time.
    let never: ModelRow =
        serde_json::from_str(r#"{"id":"m","state":"running","last_activity":1}"#).unwrap();
    let no_window: ModelRow = serde_json::from_str(
        r#"{"id":"m","state":"running","last_activity":1,"context_used":40000}"#,
    )
    .unwrap();
    assert_eq!(never.context_used, None);
    assert_eq!(no_window.context_used, Some(40_000));
    assert_eq!(no_window.context_window, None);
    assert_eq!(no_window.context_pct, None);
}

#[test]
fn a_context_field_of_the_wrong_type_is_refused_rather_than_defaulted() {
    // `absent_or_typed`: absent is fine, present-but-wrong is not. A string
    // where a number belongs must not read as "no reading".
    assert!(serde_json::from_str::<ModelRow>(
        r#"{"id":"m","state":"running","last_activity":1,"context_pct":"lots"}"#
    )
    .is_err());
}

#[test]
fn a_compact_ack_names_its_outcome_in_the_words_the_app_matches_on() {
    for (result, word) in [
        (CompactResult::Compacted, "compacted"),
        (CompactResult::Busy, "busy"),
        (CompactResult::Refused, "refused"),
        (CompactResult::Failed, "failed"),
        (CompactResult::Unanswered, "unanswered"),
    ] {
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            format!("\"{word}\"")
        );
    }
}

#[test]
fn a_compact_ack_with_nothing_to_add_leaves_the_detail_off() {
    let ack = CompactAck {
        model_id: "m".into(),
        nonce: "n".into(),
        result: CompactResult::Compacted,
        detail: None,
    };
    assert_eq!(
        serde_json::to_value(&ack).unwrap(),
        serde_json::json!({ "model_id": "m", "nonce": "n", "result": "compacted" })
    );
}

// ---------------------------------------------------------------------------
// Which model a resident's harness is running, and which it offers.

/// A helper for the rows below, in the state a resident that has reported
/// nothing about its model is published in — which is every row a shim older
/// than these two fields produces.
#[test]
fn model_row_finished_metadata_defaults_omits_and_rejects_malformed() {
    let old = serde_json::json!({ "id": "m", "state": "running", "last_activity": 1 });
    let row: ModelRow = serde_json::from_value(old.clone()).unwrap();
    let encoded = serde_json::to_value(row).unwrap();
    for field in [
        "finished_children",
        "failed_children",
        "finished_generation",
    ] {
        assert!(encoded.get(field).is_none());
    }
    let mut with = old.clone();
    with["finished_children"] = 4.into();
    with["failed_children"] = 2.into();
    with["finished_generation"] = "opaque".into();
    let encoded = serde_json::to_value(serde_json::from_value::<ModelRow>(with).unwrap()).unwrap();
    assert_eq!(encoded["finished_children"], 4);
    assert_eq!(encoded["failed_children"], 2);
    assert_eq!(encoded["finished_generation"], "opaque");
    for field in ["finished_children", "failed_children"] {
        for value in [
            serde_json::Value::Null,
            "1".into(),
            (-1).into(),
            serde_json::json!(0.5),
            serde_json::json!(1_u64 << 32),
            true.into(),
        ] {
            let mut malformed = old.clone();
            malformed[field] = value;
            assert!(
                serde_json::from_value::<ModelRow>(malformed).is_err(),
                "{field}"
            );
        }
        let mut zero = old.clone();
        zero[field] = 0.into();
        let encoded =
            serde_json::to_value(serde_json::from_value::<ModelRow>(zero).unwrap()).unwrap();
        assert!(encoded.get(field).is_none());
    }
    for value in [
        serde_json::Value::Null,
        3.into(),
        false.into(),
        serde_json::json!([]),
    ] {
        let mut malformed = old.clone();
        malformed["finished_generation"] = value;
        assert!(serde_json::from_value::<ModelRow>(malformed).is_err());
    }
}

fn a_row_reporting_no_model() -> ModelRow {
    ModelRow {
        id: "m".into(),
        state: "running".into(),
        last_activity: 1,
        dir: "/d".into(),
        created_at: 0,
        name: None,
        workspace_id: None,
        workspace_label: None,
        parent_id: None,
        origin: None,
        capabilities: None,
        execution_kind: None,
        execution_owner_id: None,
        authority_owner_id: None,
        execution_scope: None,
        native_state: None,
        native_task_label: None,
        native_generation: None,
        native_capabilities: None,
        reason: None,
        pending_approvals: None,
        harness: Harness::ClaudeCode,
        context_pct: None,
        context_used: None,
        context_window: None,
        context_threshold_pct: None,
        harness_model: None,
        harness_models: None,
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    }
}

#[test]
fn a_row_that_reports_no_model_stays_the_bytes_it_is_today() {
    // The map is published only when its bytes change, so a field written on
    // every row would rewrite every row whenever any one of them moved. Absent
    // is also the fact itself here: it is what a shim older than these fields
    // looks like, and the screen has a sentence for that rather than a blank.
    let body = serde_json::to_string(&a_row_reporting_no_model()).unwrap();
    assert!(
        !body.contains("harness_model"),
        "an unreported model reached the wire: {body}"
    );
}

#[test]
fn a_reported_model_and_the_list_beside_it_survive_a_round_trip_whole() {
    // The two are separate facts and both are read on the phone: the title
    // draws the first, the picker draws a row per entry of the second.
    let row = ModelRow {
        harness_model: Some("claude-opus-5".into()),
        harness_models: Some(vec!["opus".into(), "sonnet".into()]),
        provider: None,
        ..a_row_reporting_no_model()
    };
    let back: ModelRow = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
    assert_eq!(back, row);
    assert_ne!(
        back.harness_model.as_deref(),
        back.harness_models.as_ref().map(|l| l[0].as_str()),
        "the reported model and the first offered one are not the same string, \
         and nothing here may make them one"
    );
}

#[test]
fn a_model_field_that_is_present_and_not_a_model_is_refused_rather_than_defaulted() {
    // `absent_or_typed` on both, which buys the `null` half of this: a plain
    // `Option` reads an explicit null as `None`, and `None` here is the claim
    // that nothing was reported — a different fact, answered with a different
    // sentence, from a server that reported a null it never sends.
    for body in [
        r#"{"id":"m","state":"running","last_activity":1,"harness_model":7}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_model":null}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_models":"opus"}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_models":null}"#,
    ] {
        assert!(
            serde_json::from_str::<ModelRow>(body).is_err(),
            "read as an unreported model: {body}"
        );
    }
}

#[test]
fn a_row_from_a_server_that_predates_these_fields_still_reads() {
    // The leniency rule: absent is tolerated, so a server older than a field is
    // still legible and an additive change needs no version bump.
    let row: ModelRow =
        serde_json::from_str(r#"{"id":"m","state":"running","last_activity":1}"#).unwrap();
    assert_eq!(row.harness_model, None);
    assert_eq!(row.harness_models, None);
}

#[test]
fn a_harness_model_ack_names_its_outcome_in_the_words_the_app_matches_on() {
    for (result, word) in [
        (HarnessModelResult::Accepted, "accepted"),
        (HarnessModelResult::Busy, "busy"),
        (HarnessModelResult::Refused, "refused"),
        (HarnessModelResult::Failed, "failed"),
        (HarnessModelResult::Unanswered, "unanswered"),
    ] {
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            format!("\"{word}\"")
        );
    }
}

#[test]
fn a_harness_model_ack_with_nothing_to_add_leaves_the_detail_off() {
    let ack = HarnessModelAck {
        model_id: "m".into(),
        nonce: "n".into(),
        result: HarnessModelResult::Accepted,
        detail: None,
    };
    assert_eq!(
        serde_json::to_value(&ack).unwrap(),
        serde_json::json!({ "model_id": "m", "nonce": "n", "result": "accepted" })
    );
}

#[test]
fn a_harness_model_ack_carries_the_sentence_that_explains_a_refusal() {
    // A refusal's whole content is its sentence: two of them are possible and
    // they are answered differently, so dropping the detail leaves the operator
    // with a word that cannot tell them apart.
    let ack = HarnessModelAck {
        model_id: "m".into(),
        nonce: "n".into(),
        result: HarnessModelResult::Refused,
        detail: Some("That model is not one this session offers.".into()),
    };
    let back: HarnessModelAck =
        serde_json::from_str(&serde_json::to_string(&ack).unwrap()).unwrap();
    assert_eq!(back, ack);
}

#[test]
fn a_harness_model_ack_reads_under_its_own_kind_and_no_other() {
    assert_eq!(
        HarnessModelAck::KINDS,
        &["harness_model_ack"],
        "the kind the app subscribes under moved"
    );
}

#[test]
fn native_activity_contract_round_trips_and_defaults_to_no_measured_controls() {
    use proto::payload::{ExecutionKind, NativeCapabilities, NativeExecutionScope, NativeState};

    let legacy: ModelRow = serde_json::from_value(serde_json::json!({
        "id": "old", "state": "running", "last_activity": 1
    }))
    .expect("a row from before the native fields");
    assert_eq!(legacy.execution_kind, None);
    assert_eq!(legacy.execution_owner_id, None);
    assert_eq!(legacy.authority_owner_id, None);
    assert_eq!(legacy.execution_scope, None);
    assert_eq!(legacy.native_state, None);
    assert_eq!(legacy.native_generation, None);
    assert_eq!(legacy.native_capabilities, None);

    let capabilities = NativeCapabilities::default();
    assert!(!capabilities.direct_input);
    assert!(!capabilities.cooperative_cancel);
    assert!(!capabilities.context_usage);
    assert!(!capabilities.model_selection);
    assert!(!capabilities.compaction);
    assert!(!capabilities.file_root);

    let body = serde_json::json!({
        "id": "native-0123456789abcdef",
        "state": "running",
        "last_activity": 9,
        "dir": "",
        "created_at": 0,
        "execution_kind": "native",
        "execution_owner_id": "owner-1",
        "authority_owner_id": "owner-1",
        "execution_scope": "owner-unit",
        "native_state": "running",
        "native_generation": 3,
        "native_capabilities": {
            "direct_input": true,
            "cooperative_cancel": true,
            "context_usage": false,
            "model_selection": false,
            "compaction": false,
            "file_root": false
        }
    });
    let row: ModelRow = serde_json::from_value(body.clone()).expect("all native fields are typed");
    assert_eq!(row.execution_kind, Some(ExecutionKind::Native));
    assert_eq!(row.execution_owner_id.as_deref(), Some("owner-1"));
    assert_eq!(row.authority_owner_id.as_deref(), Some("owner-1"));
    assert_eq!(row.execution_scope, Some(NativeExecutionScope::OwnerUnit));
    assert_eq!(row.native_state, Some(NativeState::Running));
    assert_eq!(row.native_generation, Some(3));
    assert_eq!(
        serde_json::to_value(row).unwrap(),
        body,
        "the phone-facing native row retains every measured capability"
    );

    for (field, bad_value) in [
        ("execution_kind", serde_json::json!(false)),
        ("execution_owner_id", serde_json::json!([])),
        ("authority_owner_id", serde_json::json!([])),
        ("execution_scope", serde_json::json!("owner")),
        ("native_state", serde_json::json!("finished")),
        ("native_generation", serde_json::json!("three")),
        ("native_capabilities", serde_json::json!([])),
    ] {
        let mut malformed = body.clone();
        malformed[field] = bad_value;
        assert!(
            serde_json::from_value::<ModelRow>(malformed).is_err(),
            "accepted invalid {field}"
        );
    }
}

#[test]
fn execution_enums_use_the_locked_wire_words() {
    use proto::payload::{ExecutionKind, NativeExecutionScope, NativeState};

    for (value, wire) in [
        (ExecutionKind::Independent, "\"independent\""),
        (ExecutionKind::Native, "\"native\""),
    ] {
        assert_eq!(serde_json::to_string(&value).unwrap(), wire);
    }
    for (value, wire) in [
        (NativeExecutionScope::OwnerUnit, "\"owner-unit\""),
        (NativeExecutionScope::Remote, "\"remote\""),
        (NativeExecutionScope::Unknown, "\"unknown\""),
    ] {
        assert_eq!(serde_json::to_string(&value).unwrap(), wire);
    }
    for (value, wire) in [
        (NativeState::Discovered, "\"discovered\""),
        (NativeState::Running, "\"running\""),
        (NativeState::Cancelling, "\"cancelling\""),
        (NativeState::Completed, "\"completed\""),
        (NativeState::Cancelled, "\"cancelled\""),
        (NativeState::Failed, "\"failed\""),
        (NativeState::Unknown, "\"unknown\""),
        (NativeState::Detached, "\"detached\""),
    ] {
        assert_eq!(serde_json::to_string(&value).unwrap(), wire);
    }
}

#[test]
fn native_task_label_is_additive_but_present_values_are_validated() {
    let legacy = serde_json::json!({"id":"native-hume","state":"completed","last_activity":1,"dir":"/repo","created_at":1});
    let old: ModelRow = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(old.native_task_label, None);
    let mut current = legacy;
    current["native_task_label"] = serde_json::json!("astra_pwa_correction");
    current["future_field"] = serde_json::json!({"anything":true});
    let row: ModelRow = serde_json::from_value(current.clone()).unwrap();
    assert_eq!(
        row.native_task_label.as_deref(),
        Some("astra_pwa_correction")
    );
    for bad in [
        serde_json::Value::Null,
        serde_json::json!(7),
        serde_json::json!(""),
        serde_json::json!("/root/task"),
        serde_json::json!(".."),
        serde_json::json!("bad task"),
        serde_json::json!("x".repeat(65)),
    ] {
        current["native_task_label"] = bad;
        assert!(serde_json::from_value::<ModelRow>(current.clone()).is_err());
    }
}

#[test]
fn native_cancel_ack_is_correlated_by_model_generation_and_nonempty_nonce() {
    use proto::payload::{CancelNativeAck, CANCEL_NATIVE_ACK};

    let body = serde_json::json!({
        "model_id": "native-0123456789abcdef",
        "native_generation": 3,
        "nonce": "n-cancel",
        "result": "pending"
    });
    let ack: CancelNativeAck = read(CANCEL_NATIVE_ACK, body.clone()).unwrap();
    assert_eq!(ack.model_id, "native-0123456789abcdef");
    assert_eq!(ack.native_generation, 3);
    assert_eq!(ack.nonce, "n-cancel");
    assert_eq!(ack.result, "pending");
    assert_eq!(ack.to_body(), body);

    let mut empty_nonce = body;
    empty_nonce["nonce"] = serde_json::json!("");
    assert!(
        read::<CancelNativeAck>(CANCEL_NATIVE_ACK, empty_nonce).is_err(),
        "an empty nonce cannot correlate a cancellation acknowledgement"
    );
}

#[test]
fn a_spawned_origin_alias_reads_legacy_bytes_and_writes_the_canonical_word() {
    let old: ResidentOrigin = serde_json::from_str("\"spawned\"").unwrap();
    assert_eq!(old, ResidentOrigin::TunelSpawned);
    assert_eq!(serde_json::to_string(&old).unwrap(), "\"tunel-spawned\"");
    assert_eq!(
        serde_json::to_string(&ResidentOrigin::Native).unwrap(),
        "\"native\""
    );
}

#[test]
fn a_device_row_without_last_seen_at_reads_as_unknown_and_with_one_keeps_it() {
    use proto::payload::DeviceRow;
    let mut body = serde_json::json!({
        "device_id": "d", "name": "n", "fingerprint": "f", "enrolled_at": 1,
        "this_one": false, "revocable": true, "note": null,
    });
    let old: DeviceRow = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(old.last_seen_at, 0);
    body["last_seen_at"] = serde_json::json!(1_700_000_000_000u64);
    let new: DeviceRow = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(new.last_seen_at, 1_700_000_000_000);
    assert_eq!(serde_json::to_value(&new).unwrap(), body);
    body["last_seen_at"] = serde_json::json!("yesterday");
    assert!(serde_json::from_value::<DeviceRow>(body).is_err());
}

#[test]
fn rename_device_reads_a_name_and_rename_refused_words_are_closed() {
    use proto::payload::{
        RenameDevice, RenameRefusal, RenameRefused, DEVICE_NAME_MAX, RENAME_DEVICE, RENAME_REFUSED,
    };
    assert_eq!(DEVICE_NAME_MAX, 32);
    assert_eq!(RENAME_DEVICE, "rename_device");
    assert_eq!(RENAME_REFUSED, "rename_refused");
    let ok = RenameDevice::from_body(&serde_json::json!({"name": "Kitchen", "later": 1})).unwrap();
    assert_eq!(ok.name, "Kitchen");
    assert!(RenameDevice::from_body(&serde_json::json!({})).is_err());
    assert!(RenameDevice::from_body(&serde_json::json!({"name": 3})).is_err());
    let blank = RenameRefused {
        reason: RenameRefusal::Blank,
    };
    assert_eq!(blank.to_body(), serde_json::json!({"reason": "blank"}));
    let long = RenameRefused {
        reason: RenameRefusal::TooLong,
    };
    assert_eq!(long.to_body(), serde_json::json!({"reason": "too_long"}));
    assert!(RenameRefused::from_body(&serde_json::json!({"reason": "other"})).is_err());
    fn listed(r: RenameRefusal) -> bool {
        match r {
            RenameRefusal::Blank | RenameRefusal::TooLong => RenameRefusal::ALL.contains(&r),
        }
    }
    assert!(RenameRefusal::ALL.iter().all(|r| listed(*r)));
}

#[test]
fn a_request_refused_carries_its_command_and_nonce_and_no_reason() {
    use proto::payload::{RequestRefused, REQUEST_REFUSED};
    assert_eq!(REQUEST_REFUSED, "request_refused");
    let refused = RequestRefused {
        command: "preview".into(),
        nonce: "n1".into(),
    };
    assert_eq!(
        refused.to_body(),
        serde_json::json!({"command": "preview", "nonce": "n1"})
    );
    assert_eq!(
        RequestRefused::from_body(&refused.to_body()).unwrap(),
        refused
    );
    assert!(RequestRefused::from_body(&serde_json::json!({"command": "preview"})).is_err());
    assert!(
        RequestRefused::from_body(&serde_json::json!({"command": "preview", "nonce": ""})).is_err(),
        "an empty nonce correlates with nothing"
    );
}

#[test]
fn a_row_without_a_provider_omits_the_key_and_one_with_it_writes_the_word() {
    let mut row = a_row_reporting_no_model();
    let plain = serde_json::to_value(&row).unwrap();
    assert!(plain.get("provider").is_none(), "{plain}");
    row.provider = Some(proto::harness::Provider::Ollama);
    let with = serde_json::to_value(&row).unwrap();
    assert_eq!(with["provider"], "ollama");
    let back: ModelRow = serde_json::from_value(with).unwrap();
    assert_eq!(back.provider, Some(proto::harness::Provider::Ollama));
}

// ------------------------------------------- the models a launch can start on

#[test]
fn launch_models_answer_keeps_place_and_default_off_the_wire_when_absent() {
    use proto::payload::{LaunchModelEntry, LaunchModelsAnswer, ModelPlace, LAUNCH_MODELS_ANSWER};
    let claude = LaunchModelsAnswer {
        nonce: "n1".into(),
        models: vec![LaunchModelEntry {
            id: "opus".into(),
            label: "opus".into(),
            place: None,
        }],
        recent: vec![],
        default: None,
        unreachable: false,
    };
    assert_eq!(
        claude.to_body(),
        serde_json::json!({
            "nonce": "n1",
            "models": [{ "id": "opus", "label": "opus" }],
            "recent": [],
            "unreachable": false,
        }),
        "an absent place or default was written rather than left off"
    );
    let ollama = serde_json::json!({
        "nonce": "n2",
        "models": [
            { "id": "gemma4:e4b", "label": "gemma4:e4b", "place": "local" },
            { "id": "glm-5.3:cloud", "label": "glm-5.3", "place": "cloud" },
        ],
        "recent": ["glm-5.3:cloud"],
        "default": "gemma4:e4b",
        "unreachable": false,
    });
    let back: LaunchModelsAnswer = read(LAUNCH_MODELS_ANSWER, ollama.clone()).unwrap();
    assert_eq!(back.models[0].place, Some(ModelPlace::Local));
    assert_eq!(back.models[1].place, Some(ModelPlace::Cloud));
    assert_eq!(back.default.as_deref(), Some("gemma4:e4b"));
    assert_eq!(
        back.to_body(),
        ollama,
        "the answer does not write back what it read"
    );
}

#[test]
fn an_unknown_place_word_is_refused() {
    use proto::payload::{LaunchModelsAnswer, LAUNCH_MODELS_ANSWER};
    // A place is drawn as a tag on the wheel; a word with no tag is not a
    // place this reader can say anything true about.
    refused::<LaunchModelsAnswer>(
        LAUNCH_MODELS_ANSWER,
        serde_json::json!({
            "nonce": "n1",
            "models": [{ "id": "x", "label": "x", "place": "mars" }],
            "recent": [],
            "unreachable": false,
        }),
    );
}

#[test]
fn a_launch_refusal_word_is_minted_from_its_closed_set() {
    use proto::payload::LaunchRefusal;
    assert_eq!(
        LaunchRefusal::ModelNotOffered.as_wire(),
        "model_not_offered"
    );
    assert_eq!(LaunchRefusal::ALL, [LaunchRefusal::ModelNotOffered]);
}

#[test]
fn a_refusal_carries_its_nonce_only_when_it_has_one() {
    let with = Refused::new(RefusedCommand::LaunchModels, RefusalReason::Stale)
        .carrying(Some("0a1b2c3d4e5f6071"));
    assert_eq!(
        with.to_body(),
        serde_json::json!({ "command": "launch_models", "because": "stale", "nonce": "0a1b2c3d4e5f6071" }),
    );
    let back: Refused = read(REFUSED, with.to_body()).unwrap();
    assert_eq!(back.nonce.as_deref(), Some("0a1b2c3d4e5f6071"));
    // An older record, with no nonce at all, reads as before.
    let old: Refused = read(
        REFUSED,
        serde_json::json!({ "command": "launch", "because": "stale" }),
    )
    .unwrap();
    assert_eq!(old.nonce, None);
    // A nonce that is not short lowercase hex is not carried: the record's rule
    // that a refused frame's own bytes do not travel stays true for anything
    // that could be a sender's text.
    for not_hex in ["", "ABCDEF", "n-1", &"a".repeat(65), "0a1b\n"] {
        let without =
            Refused::new(RefusedCommand::Launch, RefusalReason::Stale).carrying(Some(not_hex));
        assert_eq!(without.nonce, None, "{not_hex:?} was carried");
    }
    assert_eq!(
        Refused::new(RefusedCommand::Launch, RefusalReason::Stale)
            .carrying(Some(&"f".repeat(64)))
            .nonce
            .map(|n| n.len()),
        Some(64)
    );
}

// ------------------------------------------------------------ resolve_paths

/// The direct request/answer envelope, whose resident id is absent. Both
/// counters are at their last value so the measurement below does not lean
/// on today's shorter stamps.
fn widest_frame(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: u64::MAX,
        ts: u64::MAX,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The serialized size of the largest request with `count` candidates of
/// `bytes` bytes each. Every byte of every string the device controls is a
/// control character, which JSON writes as six bytes and nothing writes wider.
fn maximal_request_frame_bytes(count: usize, bytes: usize) -> usize {
    use proto::payload::{ResolvePaths, MAX_NONCE_BYTES, RESOLVE_PATHS};
    let widest = "\u{1}".repeat(MAX_NONCE_BYTES);
    let body = serde_json::to_value(ResolvePaths {
        model_id: widest.clone(),
        nonce: widest,
        candidates: vec!["\u{1}".repeat(bytes); count],
    })
    .unwrap();
    proto::frame::encode(&widest_frame(RESOLVE_PATHS, body))
        .unwrap()
        .len()
}

/// The serialized size of the largest answer with `count` results of `bytes`
/// bytes each. A resolved path carries no control character, so its widest
/// character is one JSON escapes to two bytes; the nonce is the device's and
/// is measured at six.
fn maximal_answer_frame_bytes(count: usize, bytes: usize) -> usize {
    use proto::payload::{ResolvePathsAnswer, ResolvedPath, MAX_NONCE_BYTES, RESOLVE_PATHS_ANSWER};
    let answer = ResolvePathsAnswer::results(
        "\u{1}".repeat(MAX_NONCE_BYTES),
        vec![
            Some(ResolvedPath {
                path: "\\".repeat(bytes),
            });
            count
        ],
    );
    proto::frame::encode(&widest_frame(RESOLVE_PATHS_ANSWER, answer.to_body()))
        .unwrap()
        .len()
}

#[test]
fn resolve_paths_body_bounds() {
    use proto::payload::{
        ResolvePaths, MAX_NONCE_BYTES, MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES,
    };
    let body = |count: usize, bytes: usize, nonce: usize| {
        serde_json::json!({
            "model_id": "tunel-a1b2",
            "nonce": "a".repeat(nonce),
            "candidates": vec!["c".repeat(bytes); count],
        })
    };
    // Exactly at every bound is a request.
    let widest = ResolvePaths::from_body(&body(
        MAX_RESOLVE_CANDIDATES,
        MAX_RESOLVE_CANDIDATE_BYTES,
        MAX_NONCE_BYTES,
    ))
    .expect("a request at every bound is read");
    assert_eq!(widest.candidates.len(), MAX_RESOLVE_CANDIDATES);
    assert_eq!(widest.model_id, "tunel-a1b2");

    // One past each bound is not, and each is refused for its own field.
    let field = |body: serde_json::Value| match ResolvePaths::from_body(&body) {
        Err(PayloadError::Invalid { field, .. }) => field,
        other => panic!("{body} was not refused as invalid: {other:?}"),
    };
    assert_eq!(field(body(MAX_RESOLVE_CANDIDATES + 1, 1, 16)), "candidates");
    assert_eq!(
        field(body(1, MAX_RESOLVE_CANDIDATE_BYTES + 1, 16)),
        "candidates"
    );
    assert_eq!(field(body(1, 1, MAX_NONCE_BYTES + 1)), "nonce");
    let mut wide_id = body(1, 1, 16);
    wide_id["model_id"] = "m".repeat(MAX_NONCE_BYTES + 1).into();
    assert_eq!(field(wide_id), "model_id");

    // The two tokens that exist to be matched match nothing when empty.
    for empty in ["nonce", "model_id"] {
        let mut b = body(1, 1, 16);
        b[empty] = "".into();
        assert!(
            matches!(ResolvePaths::from_body(&b), Err(PayloadError::Empty { field }) if field == empty),
            "an empty {empty} was read"
        );
    }
    // Nothing to resolve is still a question with an answer.
    assert!(ResolvePaths::from_body(&body(0, 0, 16)).is_ok());
    // A candidate that is not a string is refused by type, like any field.
    assert!(matches!(
        ResolvePaths::from_body(
            &serde_json::json!({ "model_id": "m1", "nonce": "n1", "candidates": [7] })
        ),
        Err(PayloadError::Malformed { .. })
    ));
}

#[test]
fn resolve_paths_answer_round_trips_busy_and_results() {
    use proto::payload::{
        ResolvePathsAnswer, ResolvedPath, MAX_RESOLVED_PATH_BYTES, MAX_RESOLVE_CANDIDATES,
        RESOLVE_PATHS_ANSWER,
    };
    // Busy says nothing about any candidate, and says so in its bytes: it is
    // not an empty list, which would read as "none of them is a file".
    let busy = ResolvePathsAnswer::busy("n1".into());
    let busy_body = serde_json::json!({ "nonce": "n1", "busy": true });
    assert_eq!(busy.to_body(), busy_body);
    let back: ResolvePathsAnswer = read(RESOLVE_PATHS_ANSWER, busy_body.clone()).unwrap();
    assert!(back.busy);
    assert_eq!(back.results, None);
    assert_eq!(back.to_body(), busy_body);

    // One result per candidate, in order; an unresolved one is a null.
    let found = |path: &str| Some(ResolvedPath { path: path.into() });
    let results = ResolvePathsAnswer::results(
        "n2".into(),
        vec![found("crates/proto/src/payload.rs"), None, found("a..b.md")],
    );
    let results_body = serde_json::json!({
        "nonce": "n2",
        "results": [{ "path": "crates/proto/src/payload.rs" }, null, { "path": "a..b.md" }],
    });
    assert_eq!(results.to_body(), results_body);
    let back: ResolvePathsAnswer = read(RESOLVE_PATHS_ANSWER, results_body.clone()).unwrap();
    assert!(!back.busy);
    assert_eq!(back, results);
    assert_eq!(back.to_body(), results_body);
    // An answer for no candidates is a list, not busy.
    let none: ResolvePathsAnswer = read(
        RESOLVE_PATHS_ANSWER,
        serde_json::json!({ "nonce": "n3", "results": [] }),
    )
    .unwrap();
    assert_eq!(none.results, Some(vec![]));

    // Neither, and both, are not answers.
    for body in [
        serde_json::json!({ "nonce": "n1" }),
        serde_json::json!({ "nonce": "n1", "busy": false }),
        serde_json::json!({ "nonce": "n1", "busy": true, "results": [] }),
        serde_json::json!({ "nonce": "", "busy": true }),
        serde_json::json!({ "nonce": "n1", "results": null }),
        serde_json::json!({ "nonce": "n1", "results": [{}] }),
        serde_json::json!({ "nonce": "n1", "results": [""] }),
    ] {
        refused::<ResolvePathsAnswer>(RESOLVE_PATHS_ANSWER, body);
    }
    // A path the server would have answered null for is not one it writes.
    let too_long = "p".repeat(MAX_RESOLVED_PATH_BYTES + 1);
    for path in [
        "",
        "/etc/passwd",
        "../outside",
        "a/../../outside",
        "a/..",
        "tab\there",
        too_long.as_str(),
    ] {
        let err = refused::<ResolvePathsAnswer>(
            RESOLVE_PATHS_ANSWER,
            serde_json::json!({ "nonce": "n1", "results": [{ "path": path }] }),
        );
        assert!(
            matches!(
                err,
                PayloadError::Invalid {
                    field: "results",
                    ..
                } | PayloadError::Empty { .. }
            ),
            "{path:?}: {err}"
        );
    }
    let at_bound = "p".repeat(MAX_RESOLVED_PATH_BYTES);
    read::<ResolvePathsAnswer>(
        RESOLVE_PATHS_ANSWER,
        serde_json::json!({ "nonce": "n1", "results": [{ "path": at_bound }] }),
    )
    .expect("a path at the bound is one the server writes");
    // More results than a request may carry candidates answers no request.
    refused::<ResolvePathsAnswer>(
        RESOLVE_PATHS_ANSWER,
        serde_json::json!({
            "nonce": "n1",
            "results": vec![serde_json::Value::Null; MAX_RESOLVE_CANDIDATES + 1],
        }),
    );
}

#[test]
fn finished_children_request_forms_are_exclusive_and_the_ids_bound_fits_one_frame() {
    use proto::payload::{
        FinishedChildrenRequest, MAX_FINISHED_CHILD_IDS, MAX_FINISHED_CHILD_ID_BYTES,
        MAX_FINISHED_CHILD_NONCE_BYTES,
    };
    assert!(matches!(
        FinishedChildrenRequest::from_body(&serde_json::json!({
            "model_id": "owner", "nonce": "n", "after": "7:child"
        })),
        Ok(FinishedChildrenRequest::List { .. })
    ));
    assert!(matches!(
        FinishedChildrenRequest::from_body(&serde_json::json!({
            "nonce": "n", "ids": ["child"]
        })),
        Ok(FinishedChildrenRequest::Ids { .. })
    ));
    for malformed in [
        serde_json::json!({ "nonce": "n" }),
        serde_json::json!({ "model_id": "owner", "nonce": "n", "ids": ["child"] }),
        serde_json::json!({ "nonce": "n", "ids": ["child"], "after": "7:child" }),
        serde_json::json!({ "nonce": "n", "ids": ["child"], "after": null }),
        serde_json::json!({ "nonce": "n", "ids": ["child"], "after": 7 }),
        serde_json::json!({ "nonce": "n", "ids": [] }),
        serde_json::json!({ "model_id": "owner", "nonce": "n", "after": "bad" }),
    ] {
        assert!(
            FinishedChildrenRequest::from_body(&malformed).is_err(),
            "{malformed}"
        );
    }

    let ids = (0..MAX_FINISHED_CHILD_IDS)
        .map(|_| "\u{1}".repeat(MAX_FINISHED_CHILD_ID_BYTES))
        .collect::<Vec<_>>();
    let frame = proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: u64::MAX,
        ts: u64::MAX,
        kind: proto::payload::FINISHED_CHILDREN.into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({
            "nonce": "\u{1}".repeat(MAX_FINISHED_CHILD_NONCE_BYTES), "ids": ids
        })),
        blob_ref: None,
        part: None,
        parts: None,
    };
    assert!(serde_json::to_vec(&frame).unwrap().len() <= proto::frame::MAX_FRAME_BYTES);
    assert!(FinishedChildrenRequest::from_body(frame.body.as_ref().unwrap()).is_ok());
}

#[test]
fn finished_children_answer_round_trips_both_forms_and_empty_generation_sentinel() {
    use proto::payload::{
        FinishedChildEntry, FinishedChildRow, FinishedChildrenAnswer, ModelRow,
        FINISHED_CHILDREN_ANSWER,
    };
    let row: ModelRow = serde_json::from_value(serde_json::json!({
        "id": "child", "state": "completed", "last_activity": 7
    }))
    .unwrap();
    let list = FinishedChildrenAnswer::list(
        "n-list".into(),
        "".into(),
        vec![FinishedChildRow {
            row: row.clone(),
            slim: true,
        }],
        1,
        None,
    );
    let back: FinishedChildrenAnswer = read(FINISHED_CHILDREN_ANSWER, list.to_body()).unwrap();
    assert_eq!(back, list);
    assert_eq!(
        back.finished_generation, "",
        "the empty hidden-set sentinel is required"
    );
    let ids = FinishedChildrenAnswer::ids(
        "n-ids".into(),
        "opaque".into(),
        vec![
            FinishedChildEntry::row(FinishedChildRow { row, slim: false }),
            FinishedChildEntry::absent("gone".into()),
            FinishedChildEntry::retry("later".into()),
        ],
    );
    let back: FinishedChildrenAnswer = read(FINISHED_CHILDREN_ANSWER, ids.to_body()).unwrap();
    assert_eq!(back, ids);
    for malformed in [
        serde_json::json!({
            "nonce": "n", "finished_generation": "", "entries": [], "next": "7:child"
        }),
        serde_json::json!({
            "nonce": "n", "finished_generation": "", "rows": [], "total": 0, "next": ""
        }),
        serde_json::json!({
            "nonce": "n", "finished_generation": "", "rows": [], "total": 0, "next": "bad"
        }),
    ] {
        refused::<FinishedChildrenAnswer>(FINISHED_CHILDREN_ANSWER, malformed);
    }
}

#[test]
fn a_maximal_request_and_a_maximal_escaped_answer_each_fit_one_frame() {
    use proto::frame::MAX_FRAME_BYTES;
    use proto::payload::{
        ResolvePaths, ResolvePathsAnswer, ResolvedPath, MAX_NONCE_BYTES, MAX_RESOLVED_PATH_BYTES,
        MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES, RESOLVE_PATHS_ANSWER,
    };
    const N: usize = MAX_RESOLVE_CANDIDATES;
    const C: usize = MAX_RESOLVE_CANDIDATE_BYTES;
    const P: usize = MAX_RESOLVED_PATH_BYTES;

    // The two bodies measured are ones the checks admit, or the measurement
    // would be of something that never travels.
    let widest = "\u{1}".repeat(MAX_NONCE_BYTES);
    ResolvePaths::from_body(&serde_json::json!({
        "model_id": widest, "nonce": widest, "candidates": vec!["\u{1}".repeat(C); N],
    }))
    .expect("the maximal request is a request");
    let answer = ResolvePathsAnswer::results(
        widest.clone(),
        vec![
            Some(ResolvedPath {
                path: "\\".repeat(P),
            });
            N
        ],
    );
    read::<ResolvePathsAnswer>(RESOLVE_PATHS_ANSWER, answer.to_body())
        .expect("the maximal answer is an answer");

    let request = maximal_request_frame_bytes(N, C);
    let answer = maximal_answer_frame_bytes(N, P);
    assert!(request <= MAX_FRAME_BYTES, "a maximal request is {request}");
    assert!(answer <= MAX_FRAME_BYTES, "a maximal answer is {answer}");

    // And the bounds are the frame's, not round numbers under it: one more of
    // anything is a frame the tunnel drops.
    assert!(maximal_request_frame_bytes(N, C + 1) > MAX_FRAME_BYTES);
    assert!(maximal_answer_frame_bytes(N, P + 1) > MAX_FRAME_BYTES);
    assert!(maximal_request_frame_bytes(N + 1, C) > MAX_FRAME_BYTES);
    assert!(maximal_answer_frame_bytes(N + 1, P) > MAX_FRAME_BYTES);
}

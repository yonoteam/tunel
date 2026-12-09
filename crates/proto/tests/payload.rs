//! What a server→device body is allowed to say.
//!
//! Unless a test says otherwise, each accepted exemplar here is the
//! **literal body a construction site builds**, copied from that site rather
//! than invented. Each is asserted twice: it reads back into the type, and the
//! type writes it out again byte for byte. A payload type that parsed the wire
//! but wrote a different shape would change the protocol without any error
//! as soon as a handler used it.
//!
//! The tests are grouped by three rules:
//!
//! * **a present field of the wrong type is refused**. Reading such a field
//!   through a default and acting on the default is the fault class this
//!   typed boundary was built to prevent.
//! * **an absent field is tolerated**, so a body from a server that predates
//!   a field still parses, which allows an additive change without a version
//!   bump.
//! * **unknown fields are tolerated** everywhere. Only a *signed* payload
//!   refuses them, and none of these is signed.
//!
//! `null` is a fourth case that does not follow from the other three, so it
//! is asserted field by field: it is refused wherever the server never sends
//! one, and accepted at exactly the three places where the server does.

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::harness::Harness;
use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::{
    Activity, ApprovalAck, ChatAck, CommandAck, CompactAck, CompactResult, Entry, ExecutionKind,
    FileEntry, FileListing, FileWindow, ForgetManyAck, FoundTranscript, HarnessModelAck,
    HarnessModelEntry, HarnessModelResult, Heartbeat, LaunchAck, Listing, ModelRow, NativeState,
    NotifyState, PayloadError, PreviewReady, Refused, ResidentCapabilities, ResidentExited,
    ResidentOrigin, ServerPayload, APPROVAL_ACK, CHAT_ACK, FILE_LISTING, FILE_WINDOW, FORGET_ACK,
    FORGET_MANY_ACK, FOUND_TRANSCRIPT, FOUND_TRANSCRIPT_REFUSALS, HEARTBEAT, LAUNCH_ACK, LISTING,
    MODELS, NOTIFY_STATE, PREVIEW_READY, REFUSED, RESIDENT_EXITED, RESUME_ACK, STOP_ACK,
};

/// A whole (unsplit) record on the control channel, which is the frame every
/// one of these kinds is sent in.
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
    // In the undelivered shape the daemon sends `reason` as an explicit null
    // when it has no reason to give.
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
    // The error arm of `serve_browse` omits both fields, so a type that
    // required either would refuse every browse failure, which is the answer
    // the operator most needs to see.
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

// The three bodies that answer the file explorer inside a conversation.
// Unlike the other exemplars in this file these were written from the design
// rather than copied from a construction site, and the control plane's
// `read.rs`, which builds them, must match these bytes.

#[test]
fn a_file_listing_carries_one_directory_inside_a_session() {
    let body = serde_json::json!({
        "model_id": "tunel-a1b2",
        // The path is relative to the session root, so no path the phone holds
        // can name anything above the resident's own directory. "" is the root.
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
    // An uncapped listing omits the `truncated` key rather than sending zero.
    // The count is sent only when entries were left out.
    assert_eq!(listing.truncated, None);
    assert_eq!(listing.to_body(), body);
}

#[test]
fn a_capped_file_listing_says_how_many_it_left_out() {
    // Without a cap a `node_modules` listing exceeds the link's frame limit
    // and is replaced entirely by the oversize marker, so the directory could
    // never be shown. The count lets the app report how many entries were
    // left out.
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
    // `total` is the size of the whole file, so the scroll rail can size
    // itself without a second round trip. `offset` and `length` are the
    // window's byte range, widened outward to character boundaries.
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
    // Above the line-count ceiling the server does not count lines, and the
    // reader shows a percentage instead. The field is absent, neither null
    // nor zero, because a 1-based line number has no value meaning "unknown".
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
    // `refused` holds `not_text`, `unreadable` or `too_large` in place of the
    // text. The reason is sent as a machine word that the app turns into a
    // sentence, the same shape refusals take elsewhere on this wire.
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
    // One page of a Claude Code conversation that a resident started with a
    // shell command, shown read-only on the phone. `from` and `end` are the
    // byte offsets of the first line served and of the line after the last,
    // and `size` is the file size the server read. `too_large` counts lines
    // skipped and is omitted when there were none.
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
    // `refused` is set in place of records, one machine word per reason. The
    // app's sentences for them are in `model/found-words.ts`.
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
    // A found row identifies itself through `origin`, never through
    // `native_task_label`. That field admits only `[a-z0-9_-]`, and the app
    // writes the row's label itself.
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

/// A preview is always a PDF. A body naming any other kind, including the
/// page kind an earlier server sent, is refused, so no code receives a token
/// for a document no route serves. The app's parser refuses the same bodies,
/// and the conformance vectors check that the two agree.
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
    // The field an earlier server wrote beside the page kind is now unknown,
    // and server bodies tolerate unknown fields.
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
    // `models_body` omits `reason` when there is nothing to explain, and
    // `with_pending_approval_counts` adds `pending_approvals` only to rows with
    // pending approvals. Within one map some rows carry each field and some do
    // not, and both must parse.
    let body = serde_json::json!({ "models": [
        {
            "id": "tunel-a1b2",
            // The lifecycle's wire words are kebab-case, unlike the snake_case
            // `tunel` record subtypes.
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

    // The shim path reports no exit code, as an explicit null. A type that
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
    // The literal that `publish_homeless_refusal` builds for a refused
    // command that has no session to be recorded against.
    let body = serde_json::json!({ "command": "launch", "because": "missing_field" });
    let refusal: Refused = read(REFUSED, body.clone()).expect("the shape the daemon publishes");
    assert_eq!(refusal.command, "launch");
    assert_eq!(refusal.because, "missing_field");
    assert_eq!(refusal.to_body(), body);
}

#[test]
fn a_refusal_is_minted_from_the_closed_sets_and_not_from_free_text() {
    // The two words are the ones a refusal already carries on the internal
    // link. Building the body from the closed sets rather than from strings
    // keeps text the sender chose, such as an unknown field's name, out of a
    // record the operator reads.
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
    // Both fields are required, unlike most fields here, because they are
    // the record's whole content. A refusal that names no command or gives no
    // reason shows the operator a line with no content, and the record exists
    // so that every refusal is readable. The client's parser requires both,
    // and this is the side that writes them.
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
    // The fields are open strings rather than the closed enums they are built
    // from, for the same reason a row's `state` is open. An unknown word comes
    // from a newer server, and refusing the whole record over it would show
    // the operator nothing, although the record exists to inform them. The
    // phone, which holds the sentences, decides which words have one.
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
    // An ack is matched to its request by the nonce. A number read through a
    // default matches nothing, so the request waits for an answer that has
    // already arrived.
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
    // The string `"false"` is not a boolean. Read through a default, it
    // would produce the wrong answer instead of a refusal.
    refused::<ChatAck>(
        CHAT_ACK,
        serde_json::json!({ "model_id": "m1", "nonce": "n1", "delivered": "false" }),
    );
}

#[test]
fn a_listing_whose_entries_are_not_a_list_is_refused() {
    // The app's `?? []` applies only to a missing field, so a string here
    // would reach code that expects an array.
    refused::<Listing>(
        LISTING,
        serde_json::json!({ "path": "/a", "parent": serde_json::Value::Null, "entries": "b" }),
    );
}

#[test]
fn a_listing_entry_missing_a_field_refuses_the_whole_listing() {
    // An entry with a missing field is not passed on, because a partly read
    // entry renders "undefined sessions running" on a row. There is one case
    // per field, because an exemplar missing one field does not test whether
    // the other two are required.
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
    // The launch picker's entries follow the same rule for the same reason: a
    // row showing a file of `undefined` bytes is worse than a listing reported
    // as failed. There is one case per field, because an exemplar missing one
    // field does not test whether the other three are required.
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
    // The rail positions itself from the first three fields and the reader
    // takes a line number from the fourth. A string read through a default
    // here would render the window at the wrong place in the file with no
    // visible error.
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
    // Unlike most fields here, both are required. The token is the capability
    // the app fetches with, and the kind confirms the answer is a PDF, the
    // only document a preview can be. Without them the app cannot build the
    // URL.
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
    // An empty token is a different fault from an absent one: it redeems
    // nothing, so the reader must not try to fetch with it.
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
    // This body is the session list. The view cannot draw a row with no id
    // or no state, and a map with rows missing is worse than none.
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
    // `t` is the heartbeat's only field. Absent fields are tolerated for
    // servers that predate a field, and no server predates this one.
    refused::<Heartbeat>(HEARTBEAT, serde_json::json!({}));
    refused::<Heartbeat>(HEARTBEAT, serde_json::json!({ "t": "now" }));
}

#[test]
fn a_correlation_token_that_correlates_with_nothing_is_refused() {
    // An empty token, as distinct from an absent one, matches either every
    // pending entry or none, depending on the lookup. Neither result answers
    // a request.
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
    // Absent fields are tolerated everywhere except where the field exists
    // only to be matched against a pending request.
    //
    // The test asserts `Malformed`, not `Empty`. Absent and empty are
    // different faults, and a reader that reported both the same way would
    // have defaulted the field and then rejected the default, which is the
    // pattern this module removes. Only `serde` names the missing field.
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
    // The envelope also names the session, and the record is filed under the
    // envelope's id, so the copy in the body is optional like other fields,
    // unlike an ack's required nonce. A session id of another type is still
    // refused.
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
    // Null is not absence. The server either always sends each of these
    // fields or omits it, so a null comes from a sender that does not follow
    // this protocol, not from an older server.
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
    // The file bodies have no field where null is meaningful. Each optional
    // field (entries dropped, a window's first line, a refusal word) is either
    // sent or omitted, and none has a state that null would express.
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
    // The three are asserted together so that adding a fourth is a visible
    // change here. Each is a construction site that writes an explicit null
    // rather than omitting the key.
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
    // The envelope and unsigned bodies tolerate unknown fields so additive
    // protocol changes need no version bump. A bump leaves a phone showing
    // nothing until the app is force-closed. Only signed payloads refuse
    // unknown fields, and none of these bodies is signed.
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
    // A reader must also accept a body that predates a field. The server now
    // always sends each of these fields, and older servers did not.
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

    // A window with every optional field absent: no line number (not
    // counted), no refusal word, and no nonce (a device that sent none gets
    // none back). `total`, `offset` and `length` are present because they are
    // required, which the next test asserts.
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
    // This is the one place in this module where an absent field is
    // deliberately refused. Zero is a legitimate offset (the top of the file),
    // so a defaulted `offset` cannot be told from a real one. A reader given a
    // body without it would draw the middle of a file as its opening lines and
    // put the rail at the top, with no visible error.
    //
    // `total` and `length` are required for the same reason. `total` sizes
    // the rail, and the reader adds `length` to the offset to request the
    // next window, so a defaulted zero there leaves a rail that cannot
    // advance.
    //
    // Restoring `#[serde(default)]` on any of the three makes the matching
    // case below pass, and no other test fails.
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
    // A record too large for one frame arrives as several frames with the
    // same sequence number, each carrying `{"chunk": …}` and distinguished by
    // `part`. These types apply only after the pieces are rejoined. A reader
    // applied to a piece would refuse a large record it should deliver, so the
    // record would appear after reopening the session but never live. The
    // named `Piece` error makes that mistake visible at once.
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
    // A listing carries its own nonce, so without the kind check it would
    // parse as an ack and be matched against a browse request's token.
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
    // Each type declares its kinds once in `KINDS`, so code that builds a body
    // cannot use another spelling. `stop_ack`, `resume_ack` and `forget_ack`
    // are the only kinds that share one shape.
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
    // Construction sites build a body and pass it to `frame(…)`, so a body
    // must serialize without a frame. Otherwise each handler would have to
    // build an unneeded frame to serialize its body.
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
        reason: None,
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
        harness_model_entries: None,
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
// Four fields, all optional, all omitted when absent. The activity map is
// published only when its bytes change, so a field written on every row would
// republish every row whenever any one row changed.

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
        harness_model_entries: None,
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
        harness_model_entries: None,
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
    // The harness documents its figure as "0-100+", so this field is a `u16`.
    //
    // The value is 300 on purpose. A `u8` holds 140, so a test at 140 passes
    // under the narrower type and checks nothing, which mutating the type
    // showed. Above 255 serde returns an error rather than wrapping, and a
    // malformed row refuses the entire activity map, so the operator would
    // lose every session from the list rather than one number from one row.
    let row: ModelRow =
        serde_json::from_str(r#"{"id":"m","state":"running","last_activity":1,"context_pct":300}"#)
            .unwrap();
    assert_eq!(row.context_pct, Some(300));
}

#[test]
fn a_harness_that_gave_no_window_is_told_apart_from_one_that_never_reported() {
    // The app shows a dash in both states but explains each with a different
    // sentence. If the wire did not distinguish them, one sentence would be
    // wrong for one of the two states.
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
    // `absent_or_typed` accepts an absent field and refuses a present field
    // of the wrong type, so a string where a number belongs does not read as
    // "no reading".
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

// A row as published for a resident that has reported nothing about its
// model, which is every row a shim older than `harness_model` and
// `harness_models` produces.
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
        harness_model_entries: None,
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
    // every row would republish every row whenever any one row changed. The
    // absent field also carries meaning here: a shim older than these fields
    // produces it, and the screen shows a sentence for that case rather than a
    // blank.
    let body = serde_json::to_string(&a_row_reporting_no_model()).unwrap();
    assert!(
        !body.contains("harness_model"),
        "an unreported model reached the wire: {body}"
    );
}

#[test]
fn a_reported_model_and_the_list_beside_it_survive_a_round_trip_whole() {
    // The phone reads both fields separately: the title shows
    // `harness_model`, and the picker shows one row per entry of
    // `harness_models`.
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
    // Both fields use `absent_or_typed`, which also refuses `null`. A plain
    // `Option` reads an explicit null as `None`, and `None` here means nothing
    // was reported, which the app explains with a different sentence. The
    // server never sends a null in these fields.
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
    // Absent fields are tolerated, so a body from a server older than a field
    // still parses and an additive change needs no version bump.
    let row: ModelRow =
        serde_json::from_str(r#"{"id":"m","state":"running","last_activity":1}"#).unwrap();
    assert_eq!(row.harness_model, None);
    assert_eq!(row.harness_models, None);
}

#[test]
fn offered_models_carry_their_names_through_a_round_trip() {
    // The sheet shows each offered model by the name its harness gives it,
    // and a switch still sends the id. An entry with no resolved model id
    // omits the field rather than writing `null`.
    let row = ModelRow {
        harness_model: Some("claude-opus-5-5".into()),
        harness_models: Some(vec!["opus".into(), "claude-opus-4-8".into()]),
        harness_model_entries: Some(vec![
            HarnessModelEntry {
                id: "opus".into(),
                label: "Opus 5.5".into(),
                resolved: Some("claude-opus-5-5".into()),
            },
            HarnessModelEntry {
                id: "claude-opus-4-8".into(),
                label: "Opus 4.8".into(),
                resolved: None,
            },
        ]),
        ..a_row_reporting_no_model()
    };
    let body = serde_json::to_value(&row).unwrap();
    assert_eq!(
        body["harness_model_entries"],
        serde_json::json!([
            {"id": "opus", "label": "Opus 5.5", "resolved": "claude-opus-5-5"},
            {"id": "claude-opus-4-8", "label": "Opus 4.8"},
        ])
    );
    let back: ModelRow = serde_json::from_value(body).unwrap();
    assert_eq!(back, row);
}

#[test]
fn a_row_without_named_models_reads_as_before_and_writes_none() {
    // A server older than the names, or a resident that offered no catalogue,
    // sends only the ids. That row still reads, and a row holding no names
    // writes none.
    let row: ModelRow = serde_json::from_str(
        r#"{"id":"m","state":"running","last_activity":1,"harness_models":["opus"]}"#,
    )
    .unwrap();
    assert_eq!(row.harness_models, Some(vec!["opus".to_string()]));
    assert_eq!(row.harness_model_entries, None);
    let body = serde_json::to_string(&row).unwrap();
    assert!(!body.contains("harness_model_entries"), "{body}");
}

#[test]
fn a_named_model_entry_of_the_wrong_shape_is_refused() {
    for body in [
        r#"{"id":"m","state":"running","last_activity":1,"harness_model_entries":null}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_model_entries":["opus"]}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_model_entries":[{"id":"opus"}]}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_model_entries":[{"id":"opus","label":"Opus","resolved":null}]}"#,
        r#"{"id":"m","state":"running","last_activity":1,"harness_model_entries":[{"id":"opus","label":7}]}"#,
    ] {
        assert!(
            serde_json::from_str::<ModelRow>(body).is_err(),
            "read a malformed entry: {body}"
        );
    }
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
    // A refusal has two possible causes with different remedies, and only the
    // `detail` sentence says which one applies. Without it the operator sees
    // a word that does not distinguish them.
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
    // The wheel draws a place as a tag, and an unknown word has no tag the
    // app could draw truthfully.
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
    let old: Refused = read(
        REFUSED,
        serde_json::json!({ "command": "launch", "because": "stale" }),
    )
    .unwrap();
    assert_eq!(old.nonce, None);
    // A nonce that is not lowercase hex of at most `CARRIED_NONCE_MAX`
    // characters is dropped.
    // A refusal record never carries the refused frame's own bytes, and a
    // nonce in any other form could be text the sender chose.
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

/// The envelope of a direct request or answer, which has no resident id.
/// `seq` and `ts` are at their maximum so the size measurement does not
/// depend on the current, shorter values.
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
/// `bytes` bytes each. Every byte of every device-controlled string is a
/// control character, which JSON escapes to six bytes, the widest escape.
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
/// bytes each. A resolved path contains no control character, so its widest
/// character is one that JSON escapes to two bytes. The nonce comes from the
/// device and is measured at six bytes per character.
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
    let widest = ResolvePaths::from_body(&body(
        MAX_RESOLVE_CANDIDATES,
        MAX_RESOLVE_CANDIDATE_BYTES,
        MAX_NONCE_BYTES,
    ))
    .expect("a request at every bound is read");
    assert_eq!(widest.candidates.len(), MAX_RESOLVE_CANDIDATES);
    assert_eq!(widest.model_id, "tunel-a1b2");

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

    // An empty `nonce` or `model_id` matches nothing, so each is refused.
    for empty in ["nonce", "model_id"] {
        let mut b = body(1, 1, 16);
        b[empty] = "".into();
        assert!(
            matches!(ResolvePaths::from_body(&b), Err(PayloadError::Empty { field }) if field == empty),
            "an empty {empty} was read"
        );
    }
    assert!(ResolvePaths::from_body(&body(0, 0, 16)).is_ok());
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
    // A busy answer makes no claim about any candidate, so it is encoded as
    // `busy: true`, not as an empty list, which would mean that no candidate
    // is a file.
    let busy = ResolvePathsAnswer::busy("n1".into());
    let busy_body = serde_json::json!({ "nonce": "n1", "busy": true });
    assert_eq!(busy.to_body(), busy_body);
    let back: ResolvePathsAnswer = read(RESOLVE_PATHS_ANSWER, busy_body.clone()).unwrap();
    assert!(back.busy);
    assert_eq!(back.results, None);
    assert_eq!(back.to_body(), busy_body);

    // One result per candidate, in order, with null for an unresolved one.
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
    let none: ResolvePathsAnswer = read(
        RESOLVE_PATHS_ANSWER,
        serde_json::json!({ "nonce": "n3", "results": [] }),
    )
    .unwrap();
    assert_eq!(none.results, Some(vec![]));

    // An answer must be exactly one of busy or a well-formed result list.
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
    // A path the server would have resolved to null is refused in an answer.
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
    // An answer with more results than a request may carry candidates
    // matches no request.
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

    // Both measured bodies must pass the checks, or the measurement would be
    // of a body that is never sent.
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

    // The bounds are set by the frame limit, not rounded below it: one more
    // candidate or byte produces a frame the tunnel drops.
    assert!(maximal_request_frame_bytes(N, C + 1) > MAX_FRAME_BYTES);
    assert!(maximal_answer_frame_bytes(N, P + 1) > MAX_FRAME_BYTES);
    assert!(maximal_request_frame_bytes(N + 1, C) > MAX_FRAME_BYTES);
    assert!(maximal_answer_frame_bytes(N + 1, P) > MAX_FRAME_BYTES);
}

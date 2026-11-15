//! Acceptance tests for the direct, paged `finished_children` read.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use proto::frame::{Frame, MAX_FRAME_BYTES, PROTO_V};
use proto::link::CpToTun;
use proto::payload::{
    ExecutionKind, FinishedChildEntry, FinishedChildRow, FinishedChildrenAnswer,
    FinishedChildrenRequest, ModelRow, NativeState, ServerPayload as _, FINISHED_CHILDREN,
    FINISHED_CHILDREN_ANSWER, MAX_FINISHED_CHILD_IDS, MAX_FINISHED_CHILD_ID_BYTES,
    MAX_FINISHED_CHILD_NONCE_BYTES,
};
use tunel_cp::registry::{Registry, ResidentState};
use tunel_cp::testing::{
    after_finished_children_snapshot, deliver_and_settle, register_resident_with, CpBuilder,
};

fn row(id: &str, parent: Option<&str>, state: Option<NativeState>, created_at: u64) -> ModelRow {
    let mut row: ModelRow = serde_json::from_value(serde_json::json!({
        "id": id, "state": state.map_or("running", NativeState::as_wire),
        "last_activity": created_at + 10
    }))
    .unwrap();
    row.dir = format!("/work/{id}");
    row.created_at = created_at;
    row.name = Some(format!("name-{id}"));
    row.workspace_id = Some("workspace".into());
    row.workspace_label = Some("Workspace".into());
    row.parent_id = parent.map(str::to_string);
    row.execution_kind = Some(if parent.is_some() {
        ExecutionKind::Native
    } else {
        ExecutionKind::Independent
    });
    row.execution_owner_id = Some(if parent.is_some() { "owner" } else { id }.into());
    row.authority_owner_id = Some(if parent.is_some() { "owner" } else { id }.into());
    row.execution_scope = Some(proto::payload::NativeExecutionScope::OwnerUnit);
    row.native_state = state;
    row.native_task_label = parent.map(|_| "task".into());
    row.native_generation = parent.map(|_| 4);
    row.reason = Some("done".into());
    row.harness_model = Some("semantic-model-id".into());
    row.harness_models = Some(vec!["semantic-model-id".into(), "other-model".into()]);
    row.stopping_note = Some("display note".into());
    row
}

fn tree(children: usize) -> Vec<ModelRow> {
    let mut rows = vec![row("owner", None, None, 1)];
    rows.extend((0..children).map(|at| {
        row(
            &format!("child-{at:03}"),
            Some("owner"),
            Some(NativeState::Completed),
            at as u64 + 2,
        )
    }));
    tunel_cp::native::finished::annotate(&mut rows);
    rows
}

fn list(model_id: &str, nonce: &str, after: Option<String>) -> FinishedChildrenRequest {
    FinishedChildrenRequest::List {
        model_id: model_id.into(),
        nonce: nonce.into(),
        after,
    }
}

fn encoded(answer: &FinishedChildrenAnswer) -> Vec<u8> {
    serde_json::to_vec(&Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: u64::MAX,
        ts: u64::MAX,
        kind: FINISHED_CHILDREN_ANSWER.into(),
        content_type: "application/json".into(),
        body: Some(answer.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    })
    .unwrap()
}

#[test]
fn a_page_is_cut_by_serialized_bytes_and_fits_one_frame() {
    let mut rows = tree(8);
    for child in &mut rows[1..] {
        child.reason = Some("\\\n".repeat(4_000));
    }
    let answer = tunel_cp::finished_children::answer(&rows, list("owner", "page", None));
    let page = answer.rows.as_ref().unwrap();
    assert!(!page.is_empty());
    assert!(page.len() < answer.total.unwrap() as usize);
    assert!(answer.next.is_some());
    assert!(encoded(&answer).len() <= MAX_FRAME_BYTES);
}

#[test]
fn a_single_oversized_row_is_sent_slim_keeping_every_reader_field() {
    let mut rows = tree(1);
    let original = rows[1].clone();
    rows[1].name = Some("n".repeat(MAX_FRAME_BYTES));
    rows[1].reason = Some("r".repeat(MAX_FRAME_BYTES));
    let answer = tunel_cp::finished_children::answer(&rows, list("owner", "slim", None));
    let slim = &answer.rows.as_ref().unwrap()[0];
    assert!(slim.slim);
    assert!(encoded(&answer).len() <= MAX_FRAME_BYTES);
    assert_eq!(slim.row.id, original.id);
    assert_eq!(slim.row.parent_id, original.parent_id);
    assert_eq!(slim.row.dir, original.dir);
    assert_eq!(slim.row.state, original.state);
    assert_eq!(slim.row.execution_kind, original.execution_kind);
    assert_eq!(slim.row.execution_owner_id, original.execution_owner_id);
    assert_eq!(slim.row.authority_owner_id, original.authority_owner_id);
    assert_eq!(slim.row.execution_scope, original.execution_scope);
    assert_eq!(slim.row.native_state, original.native_state);
    assert_eq!(slim.row.native_generation, original.native_generation);
    assert_eq!(slim.row.created_at, original.created_at);
    assert_eq!(slim.row.last_activity, original.last_activity);
    assert_eq!(slim.row.finished_children, original.finished_children);
    assert_eq!(slim.row.failed_children, original.failed_children);
    assert_eq!(slim.row.finished_generation, original.finished_generation);
    assert_eq!(slim.row.harness_model, original.harness_model);
    assert_eq!(slim.row.harness_models, original.harness_models);
    assert!(slim.row.name.as_ref().unwrap().len() < MAX_FRAME_BYTES);
    assert!(slim.row.reason.as_ref().unwrap().len() < MAX_FRAME_BYTES);
}

#[test]
fn the_ids_answer_fits_one_frame_at_the_byte_bound() {
    let id = "\u{1}".repeat(MAX_FINISHED_CHILD_ID_BYTES);
    let ids = (0..MAX_FINISHED_CHILD_IDS).map(|_| id.clone()).collect();
    let answer = tunel_cp::finished_children::answer(
        &[],
        FinishedChildrenRequest::Ids {
            nonce: "\u{1}".repeat(MAX_FINISHED_CHILD_NONCE_BYTES),
            ids,
        },
    );
    assert_eq!(answer.finished_generation, "");
    assert_eq!(
        answer.entries.as_ref().unwrap().len(),
        MAX_FINISHED_CHILD_IDS
    );
    assert!(answer
        .entries
        .as_ref()
        .unwrap()
        .iter()
        .all(|entry| entry.absent));
    assert!(encoded(&answer).len() <= MAX_FRAME_BYTES);

    // Find the exact full-row size that fits as a payload but not as a
    // complete frame. The production budget must include that envelope and
    // therefore send this row slim.
    let mut rows = tree(1);
    let generation = rows[0].finished_generation.clone().unwrap();
    let nonce = "\u{1}".repeat(MAX_FINISHED_CHILD_NONCE_BYTES);
    let mut low = 0;
    let mut high = MAX_FRAME_BYTES;
    while low < high {
        let mid = (low + high).div_ceil(2);
        rows[1].reason = Some("x".repeat(mid));
        let candidate = FinishedChildrenAnswer::ids(
            nonce.clone(),
            generation.clone(),
            vec![FinishedChildEntry::row(FinishedChildRow {
                row: rows[1].clone(),
                slim: false,
            })],
        );
        if serde_json::to_vec(&candidate.to_body()).unwrap().len() <= MAX_FRAME_BYTES {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    rows[1].reason = Some("x".repeat(low));
    let full = FinishedChildrenAnswer::ids(
        nonce.clone(),
        generation,
        vec![FinishedChildEntry::row(FinishedChildRow {
            row: rows[1].clone(),
            slim: false,
        })],
    );
    assert!(serde_json::to_vec(&full.to_body()).unwrap().len() <= MAX_FRAME_BYTES);
    assert!(encoded(&full).len() > MAX_FRAME_BYTES);
    let answer = tunel_cp::finished_children::answer(
        &rows,
        FinishedChildrenRequest::Ids {
            nonce,
            ids: vec!["child-000".into()],
        },
    );
    assert!(
        answer.entries.as_ref().unwrap()[0]
            .row
            .as_ref()
            .unwrap()
            .slim
    );
    assert!(encoded(&answer).len() <= MAX_FRAME_BYTES);
}

#[test]
fn two_individually_fitting_rows_that_overflow_together_answer_one_and_retry_the_other() {
    let mut rows = tree(2);
    for child in &mut rows[1..] {
        child.reason = Some("x".repeat(30_000));
    }
    let ids = vec![rows[1].id.clone(), rows[2].id.clone()];
    let answer = tunel_cp::finished_children::answer(
        &rows,
        FinishedChildrenRequest::Ids {
            nonce: "n".into(),
            ids,
        },
    );
    let entries = answer.entries.unwrap();
    assert!(entries[0].row.is_some());
    assert!(entries[1].retry);
}

#[test]
fn an_id_from_a_second_tree_is_retry_not_absent() {
    let mut rows = tree(1);
    rows.push(row("owner-2", None, None, 4));
    rows.push(row(
        "other-child",
        Some("owner-2"),
        Some(NativeState::Failed),
        5,
    ));
    tunel_cp::native::finished::annotate(&mut rows);
    let answer = tunel_cp::finished_children::answer(
        &rows,
        FinishedChildrenRequest::Ids {
            nonce: "n".into(),
            ids: vec!["child-000".into(), "other-child".into()],
        },
    );
    let entries = answer.entries.unwrap();
    assert!(entries[0].row.is_some());
    assert!(entries[1].retry);
    assert!(!entries[1].absent);
}

#[test]
fn cursor_paging_is_stable_and_carries_the_generation() {
    let mut rows = tree(2);
    rows[1].created_at = 8;
    rows[1].id = "child-b".into();
    rows[2].created_at = 9;
    rows[2].id = "child-a".into();
    for child in &mut rows[1..] {
        child.reason = Some("x".repeat(30_000));
    }
    tunel_cp::native::finished::annotate(&mut rows);
    let first = tunel_cp::finished_children::answer(&rows, list("owner", "n1", None));
    assert_eq!(first.rows.as_ref().unwrap()[0].row.id, "child-b");
    let second =
        tunel_cp::finished_children::answer(&rows, list("owner", "n2", first.next.clone()));
    assert_eq!(second.rows.as_ref().unwrap()[0].row.id, "child-a");
    assert_eq!(first.finished_generation, second.finished_generation);
    assert!(!first.finished_generation.is_empty());
}

#[test]
fn rows_by_id_answer_hidden_visible_and_absent_with_the_generation() {
    let rows = tree(1);
    let generation = rows[0].finished_generation.clone().unwrap();
    let answer = tunel_cp::finished_children::answer(
        &rows,
        FinishedChildrenRequest::Ids {
            nonce: "n".into(),
            ids: vec!["child-000".into(), "owner".into(), "gone".into()],
        },
    );
    assert_eq!(answer.finished_generation, generation);
    let entries = answer.entries.unwrap();
    assert!(entries[0].row.is_some());
    assert!(entries[1].row.is_some());
    assert!(entries[2].absent);
}

#[test]
fn list_counts_cursor_and_generation_come_from_one_snapshot() {
    let cp = CpBuilder::new_temp_collecting();
    register_tree(&cp.cfg.registry_path);
    register_resident_with(
        &cp.cfg.registry_path,
        "child-2",
        ResidentState::Stopped,
        |record| {
            record.name = "Child 2".into();
            record.created_at = 3;
            record.parent_id = Some("owner".into());
            record.origin = proto::payload::ResidentOrigin::Native;
            record.execution.kind = ExecutionKind::Native;
            record.execution.execution_owner_id = "owner".into();
            record.execution.authority_owner_id = "owner".into();
            record.execution.native_state = Some(NativeState::Failed);
            record.execution.native_generation = 5;
        },
    );
    let before = Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .models_body();
    let old_generation = before
        .models
        .iter()
        .find(|row| row.id == "owner")
        .unwrap()
        .finished_generation
        .clone()
        .unwrap();
    let path = cp.cfg.registry_path.clone();
    after_finished_children_snapshot(
        &cp.cp,
        Arc::new(move || {
            Registry::load_or_create(&path)
                .unwrap()
                .remove("child-2")
                .unwrap();
        }),
    );
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        request_frame(serde_json::json!({ "model_id": "owner", "nonce": "race" })),
    );
    let (_, answer) = direct_answer(&cp.sent());
    assert_eq!(answer.total, Some(2));
    assert_eq!(answer.rows.as_ref().unwrap().len(), 2);
    assert_eq!(answer.finished_generation, old_generation);
    let after = Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .models_body();
    let new_generation = after
        .models
        .iter()
        .find(|row| row.id == "owner")
        .unwrap()
        .finished_generation
        .clone()
        .unwrap();
    assert_ne!(answer.finished_generation, new_generation);
}

fn request_frame(body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 1,
        kind: FINISHED_CHILDREN.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn register_tree(path: &std::path::Path) {
    register_resident_with(path, "owner", ResidentState::Running, |record| {
        record.name = "Owner".into();
        record.created_at = 1;
    });
    register_resident_with(path, "child", ResidentState::Stopped, |record| {
        record.name = "Child".into();
        record.created_at = 2;
        record.parent_id = Some("owner".into());
        record.origin = proto::payload::ResidentOrigin::Native;
        record.execution.kind = ExecutionKind::Native;
        record.execution.execution_owner_id = "owner".into();
        record.execution.authority_owner_id = "owner".into();
        record.execution.native_state = Some(NativeState::Completed);
        record.execution.native_generation = 4;
    });
}

fn direct_answer(messages: &[CpToTun]) -> (&str, FinishedChildrenAnswer) {
    let (device_id, frame) = messages
        .iter()
        .find_map(|message| match message {
            CpToTun::Direct { device_id, frame } if frame.kind == FINISHED_CHILDREN_ANSWER => {
                Some((device_id.as_str(), frame))
            }
            _ => None,
        })
        .expect("a direct finished children answer");
    (
        device_id,
        FinishedChildrenAnswer::from_body(frame.body.as_ref().unwrap()).unwrap(),
    )
}

#[test]
fn answer_only_to_the_asker() {
    let cp = CpBuilder::new_temp_collecting();
    register_tree(&cp.cfg.registry_path);
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        request_frame(serde_json::json!({
            "model_id": "owner", "nonce": "n"
        })),
    );
    let messages = cp.sent();
    let (device_id, answer) = direct_answer(&messages);
    assert_eq!(device_id, "asking-phone");
    assert_eq!(answer.rows.unwrap().len(), 1);
    assert!(!messages
        .iter()
        .any(|message| matches!(message, CpToTun::Deliver { .. })));
}

#[test]
fn the_answer_is_sent_after_the_registry_lock_is_released() {
    let cp = CpBuilder::new_temp_collecting();
    register_tree(&cp.cfg.registry_path);
    let path = cp.cfg.registry_path.clone();
    let lock_was_free = Arc::new(AtomicBool::new(false));
    let observed = lock_was_free.clone();
    after_finished_children_snapshot(
        &cp.cp,
        Arc::new(move || {
            let opened = Registry::try_load_or_create(&path).unwrap();
            observed.store(opened.is_some(), Ordering::SeqCst);
        }),
    );
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        request_frame(serde_json::json!({
            "model_id": "owner", "nonce": "n"
        })),
    );
    assert!(lock_was_free.load(Ordering::SeqCst));
    let _ = direct_answer(&cp.sent());
}

/// Every `request_refused` the link carried, as `(device, command, nonce)`.
fn refusals(messages: &[CpToTun]) -> Vec<(String, String, String)> {
    messages
        .iter()
        .filter_map(|message| match message {
            CpToTun::Direct { device_id, frame }
                if frame.kind == proto::payload::REQUEST_REFUSED =>
            {
                let body = proto::payload::RequestRefused::from_body(frame.body.as_ref()?).ok()?;
                Some((device_id.clone(), body.command, body.nonce))
            }
            _ => None,
        })
        .collect()
}

/// A request that does not read as either form, but whose nonce does, is
/// answered to the asking device by that nonce, so the phone ends the read
/// now rather than at its deadline.
#[test]
fn an_unreadable_request_is_refused() {
    let cp = CpBuilder::new_temp_collecting();
    register_tree(&cp.cfg.registry_path);
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        request_frame(serde_json::json!({ "model_id": 5, "nonce": "n-unreadable" })),
    );
    let messages = cp.sent();
    assert_eq!(
        refusals(&messages),
        [(
            "asking-phone".to_string(),
            FINISHED_CHILDREN.to_string(),
            "n-unreadable".to_string()
        )],
        "link messages: {messages:?}"
    );
    assert_eq!(messages.len(), 1, "link messages: {messages:?}");
}

/// A request that reads but whose answer could not be built — here the
/// registry it is read from will not load — is refused by the request's own
/// nonce, to the device that asked.
#[test]
fn a_failed_read_is_refused() {
    let cp = CpBuilder::new_temp_collecting();
    std::fs::write(&cp.cfg.registry_path, b"{ not a registry").unwrap();
    deliver_and_settle(
        &cp.cp,
        "asking-phone",
        request_frame(serde_json::json!({ "model_id": "owner", "nonce": "n-failed" })),
    );
    let messages = cp.sent();
    assert_eq!(
        refusals(&messages),
        [(
            "asking-phone".to_string(),
            FINISHED_CHILDREN.to_string(),
            "n-failed".to_string()
        )],
        "link messages: {messages:?}"
    );
}

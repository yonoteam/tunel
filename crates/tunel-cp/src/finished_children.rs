//! One-snapshot answers for finished native children.

use std::collections::BTreeMap;

use proto::frame::{Frame, MAX_FRAME_BYTES, PROTO_V};
use proto::payload::{
    FinishedChildEntry, FinishedChildRow, FinishedChildrenAnswer, FinishedChildrenRequest,
    ModelRow, ServerPayload as _, FINISHED_CHILDREN_ANSWER,
};

const SLIM_TEXT_BYTES: usize = 96;

/// Builds an answer from one already-annotated registry snapshot. The function
/// does not read the registry, so the caller can release the registry lock
/// before serialization and queueing.
pub fn answer(rows: &[ModelRow], request: FinishedChildrenRequest) -> FinishedChildrenAnswer {
    match request {
        FinishedChildrenRequest::List {
            model_id,
            nonce,
            after,
        } => list_answer(rows, &model_id, nonce, after.as_deref()),
        FinishedChildrenRequest::Ids { nonce, ids } => ids_answer(rows, nonce, &ids),
    }
}

fn list_answer(
    rows: &[ModelRow],
    model_id: &str,
    nonce: String,
    after: Option<&str>,
) -> FinishedChildrenAnswer {
    let by_id = by_id(rows);
    let generation = top_level(rows, &by_id, model_id)
        .and_then(|root| rows[root].finished_generation.clone())
        .unwrap_or_default();
    let hidden = crate::native::finished::hidden_flags(rows);
    let mut candidates: Vec<&ModelRow> = rows
        .iter()
        .enumerate()
        .filter(|(index, row)| hidden[*index] && row.parent_id.as_deref() == Some(model_id))
        .map(|(_, row)| row)
        .collect();
    candidates.sort_by(|a, b| (a.created_at, a.id.as_str()).cmp(&(b.created_at, b.id.as_str())));
    let total = candidates.len() as u64;
    if let Some((created_at, id)) = after.and_then(parse_cursor) {
        candidates.retain(|row| (row.created_at, row.id.as_str()) > (created_at, id));
    }

    let mut page = Vec::new();
    for (at, row) in candidates.iter().enumerate() {
        let has_more = at + 1 < candidates.len();
        let next = has_more.then(|| cursor(row));
        let full = FinishedChildRow {
            row: (*row).clone(),
            slim: false,
        };
        let mut trial = page.clone();
        trial.push(full);
        let candidate = FinishedChildrenAnswer::list(
            nonce.clone(),
            generation.clone(),
            trial.clone(),
            total,
            next.clone(),
        );
        if fits(&candidate) {
            page = trial;
            continue;
        }

        let alone = FinishedChildrenAnswer::list(
            nonce.clone(),
            generation.clone(),
            vec![FinishedChildRow {
                row: (*row).clone(),
                slim: false,
            }],
            total,
            next.clone(),
        );
        if fits(&alone) {
            break;
        }

        let mut trial = page.clone();
        trial.push(slim_row(row));
        let candidate = FinishedChildrenAnswer::list(
            nonce.clone(),
            generation.clone(),
            trial.clone(),
            total,
            next,
        );
        if fits(&candidate) {
            page = trial;
        }
        break;
    }
    let next = (page.len() < candidates.len())
        .then(|| page.last().map(|row| cursor(&row.row)))
        .flatten();
    FinishedChildrenAnswer::list(nonce, generation, page, total, next)
}

fn ids_answer(rows: &[ModelRow], nonce: String, ids: &[String]) -> FinishedChildrenAnswer {
    let by_id = by_id(rows);
    let first_root = ids.first().and_then(|id| top_level(rows, &by_id, id));
    let generation = first_root
        .and_then(|root| rows[root].finished_generation.clone())
        .unwrap_or_default();
    let roots: Vec<Option<usize>> = ids.iter().map(|id| top_level(rows, &by_id, id)).collect();
    let mut entries: Vec<FinishedChildEntry> = ids
        .iter()
        .map(|id| match by_id.get(id.as_str()) {
            None => FinishedChildEntry::absent(id.clone()),
            Some(_) => FinishedChildEntry::retry(id.clone()),
        })
        .collect();

    for (at, id) in ids.iter().enumerate() {
        let Some(&row_at) = by_id.get(id.as_str()) else {
            continue;
        };
        if roots[at] != first_root {
            continue;
        }
        let full = FinishedChildEntry::row(FinishedChildRow {
            row: rows[row_at].clone(),
            slim: false,
        });
        let mut trial = entries.clone();
        trial[at] = full.clone();
        let answer = FinishedChildrenAnswer::ids(nonce.clone(), generation.clone(), trial.clone());
        if fits(&answer) {
            entries = trial;
            continue;
        }

        // A row is slimmed only when it does not fit in a frame by itself,
        // beside the required absent and retry entries. A row that fits alone
        // stays a retry entry, so the earlier rows already placed keep their
        // place.
        let mut alone = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if entry.absent {
                    entry.clone()
                } else {
                    FinishedChildEntry::retry(ids[index].clone())
                }
            })
            .collect::<Vec<_>>();
        alone[at] = full;
        if fits(&FinishedChildrenAnswer::ids(
            nonce.clone(),
            generation.clone(),
            alone,
        )) {
            continue;
        }

        let mut trial = entries.clone();
        trial[at] = FinishedChildEntry::row(slim_row(&rows[row_at]));
        let answer = FinishedChildrenAnswer::ids(nonce.clone(), generation.clone(), trial.clone());
        if fits(&answer) {
            entries = trial;
        }
    }
    let answer = FinishedChildrenAnswer::ids(nonce, generation, entries);
    debug_assert!(fits(&answer));
    answer
}

fn by_id(rows: &[ModelRow]) -> BTreeMap<&str, usize> {
    rows.iter()
        .enumerate()
        .map(|(at, row)| (row.id.as_str(), at))
        .collect()
}

fn top_level(rows: &[ModelRow], by_id: &BTreeMap<&str, usize>, id: &str) -> Option<usize> {
    let mut at = *by_id.get(id)?;
    let mut seen = std::collections::BTreeSet::new();
    while let Some(parent) = rows[at].parent_id.as_deref() {
        if !seen.insert(at) {
            return None;
        }
        let Some(parent_at) = by_id.get(parent) else {
            break;
        };
        at = *parent_at;
    }
    Some(at)
}

fn cursor(row: &ModelRow) -> String {
    format!("{}:{}", row.created_at, row.id)
}

fn parse_cursor(cursor: &str) -> Option<(u64, &str)> {
    let (created_at, id) = cursor.split_once(':')?;
    Some((created_at.parse().ok()?, id))
}

fn fits(answer: &FinishedChildrenAnswer) -> bool {
    let frame = Frame {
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
    };
    serde_json::to_vec(&frame).is_ok_and(|serialized| serialized.len() <= MAX_FRAME_BYTES)
}

fn slim_row(row: &ModelRow) -> FinishedChildRow {
    let mut row = row.clone();
    row.name.as_mut().map(truncate);
    row.workspace_label.as_mut().map(truncate);
    row.native_task_label.as_mut().map(truncate);
    row.reason.as_mut().map(truncate);
    row.stopping_note.as_mut().map(truncate);
    FinishedChildRow { row, slim: true }
}

fn truncate(value: &mut String) {
    if value.len() <= SLIM_TEXT_BYTES {
        return;
    }
    let mut end = SLIM_TEXT_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

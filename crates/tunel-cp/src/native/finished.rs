//! Finished-child counts and generations computed over a complete activity
//! snapshot. Map projection and finished-child listings use the same rule for
//! which rows are hidden.

use proto::payload::{ExecutionKind, ModelRow, NativeState};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A finished native child is hidden from the map only when every one of its
/// descendants is also a finished native child. Callers pass every descendant
/// from the same snapshot.
pub fn hidden_finished<'a>(
    row: &ModelRow,
    descendants: impl IntoIterator<Item = &'a ModelRow>,
) -> bool {
    let terminal_native = |r: &ModelRow| {
        r.execution_kind == Some(ExecutionKind::Native)
            && r.parent_id.is_some()
            && matches!(
                r.native_state,
                Some(NativeState::Completed | NativeState::Failed | NativeState::Cancelled)
            )
    };
    terminal_native(row) && descendants.into_iter().all(terminal_native)
}

/// Annotates every row, including rows that a later map filter may omit.
pub fn annotate(rows: &mut [ModelRow]) {
    let _ = annotate_with_hidden(rows);
}

/// Annotates a complete snapshot and returns the hidden flags the annotation
/// used. Map projection filters by these flags, so the filter and the counts
/// cannot disagree about which rows are hidden.
pub(crate) fn annotate_with_hidden(rows: &mut [ModelRow]) -> Vec<bool> {
    let hidden = hidden_flags(rows);
    let by_id: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.as_str(), i))
        .collect();
    let mut children = vec![Vec::new(); rows.len()];
    for (i, row) in rows.iter().enumerate() {
        if let Some(parent) = row.parent_id.as_deref().and_then(|p| by_id.get(p)) {
            children[*parent].push(i);
        }
    }
    let mut generations = vec![None; rows.len()];
    for (i, root) in rows.iter().enumerate() {
        if root.parent_id.is_some() || root.execution_kind != Some(ExecutionKind::Independent) {
            continue;
        }
        let mut pending = children[i].clone();
        let mut seen = BTreeSet::from([i]);
        let mut tuples = Vec::new();
        while let Some(child) = pending.pop() {
            if !seen.insert(child) {
                continue;
            }
            let row = &rows[child];
            if hidden[child] {
                tuples.push((
                    row.id.as_str(),
                    row.native_state.expect("hidden native state").as_wire(),
                    row.native_generation,
                ));
            }
            pending.extend(&children[child]);
        }
        if !tuples.is_empty() {
            tuples.sort_unstable();
            // Compact UTF-8 JSON of the sorted [id, native_state,
            // native_generation] tuples is an unambiguous digest input: strings
            // are JSON-escaped, a missing generation is null and a present one
            // is a decimal u64.
            let encoding = serde_json::to_vec(&tuples).expect("native tuples serialize");
            let digest = Sha256::digest(encoding);
            generations[i] = Some(digest[..16].iter().map(|b| format!("{b:02x}")).collect());
        }
    }
    let counts: Vec<_> = children
        .iter()
        .map(|direct| {
            let finished = direct.iter().filter(|&&child| hidden[child]);
            let count = finished.clone().count() as u32;
            let failed = finished
                .filter(|&&child| rows[child].native_state == Some(NativeState::Failed))
                .count() as u32;
            (count, failed)
        })
        .collect();
    for ((row, (finished, failed)), generation) in rows.iter_mut().zip(counts).zip(generations) {
        row.finished_children = finished;
        row.failed_children = failed;
        row.finished_generation = generation;
    }
    hidden
}

/// Which rows of a complete activity snapshot are hidden. Map annotation and
/// the on-demand listing both call this one implementation. A row whose
/// descendants form a cycle is not hidden.
pub fn hidden_flags(rows: &[ModelRow]) -> Vec<bool> {
    let by_id: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.as_str(), i))
        .collect();
    let mut children = vec![Vec::new(); rows.len()];
    for (i, row) in rows.iter().enumerate() {
        if let Some(parent) = row.parent_id.as_deref().and_then(|p| by_id.get(p)) {
            children[*parent].push(i);
        }
    }
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let mut pending = children[i].clone();
            let mut seen = BTreeSet::from([i]);
            let mut descendants = Vec::new();
            while let Some(child) = pending.pop() {
                if !seen.insert(child) {
                    return false;
                }
                descendants.push(&rows[child]);
                pending.extend(&children[child]);
            }
            hidden_finished(row, descendants)
        })
        .collect()
}

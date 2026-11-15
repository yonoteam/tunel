//! Finished-child metadata over a complete activity snapshot. The same
//! hideability rule serves map projection and finished-child listings.

use proto::payload::{ExecutionKind, ModelRow, NativeState};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A native child can leave the map only when its entire descendant set can
/// leave with it. Callers supply every descendant from the same snapshot.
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

/// Annotate every row, including rows that a later map filter may omit.
pub fn annotate(rows: &mut [ModelRow]) {
    let _ = annotate_with_hidden(rows);
}

/// Annotate a complete snapshot and return the hideability decisions produced
/// by that same descendant traversal. Map projection uses the returned flags
/// so annotation and filtering cannot independently walk the tree.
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
            // Compact UTF-8 JSON of sorted [id, native_state, native_generation]
            // tuples is unambiguous: strings are JSON escaped, missing
            // generations are null and present generations are decimal u64s.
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

/// Which rows are hideable in this complete activity snapshot. Kept as the
/// single implementation used by both map annotation and on-demand listing.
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

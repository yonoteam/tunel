//! Durable tombstones for forgotten residents, and the ordered phases of their
//! retirement.
//!
//! The first persisted phase is `Retiring`. Callers must not begin deleting
//! control, trace or registry state until that write has completed.

use crate::lockfile;
use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::message_journal::TraceDeletionReady;

const FILE_NAME: &str = "resident-retirements.json";
const FILE_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetirementPhase {
    #[serde(rename = "Retiring")]
    Retiring,
    #[serde(rename = "ControlRetired")]
    ControlRetired,
    #[serde(rename = "TraceDeleted")]
    TraceDeleted,
    #[serde(rename = "RegistryRemoved")]
    RegistryRemoved,
    #[serde(rename = "Forgotten")]
    Forgotten,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetirementTransition {
    pub phase: RetirementPhase,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetirementRecord {
    pub model_id: String,
    pub phase: RetirementPhase,
    pub history: Vec<RetirementTransition>,
    /// The message journal revision at which every surviving projection's
    /// receipt was durable, recorded before this resident's trace was deleted.
    #[serde(default)]
    pub trace_deletion_revision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetirementFile {
    version: u16,
    retirements: Vec<RetirementRecord>,
}

impl Default for RetirementFile {
    fn default() -> Self {
        Self {
            version: FILE_VERSION,
            retirements: Vec::new(),
        }
    }
}

pub struct RetirementStore {
    path: PathBuf,
    _lock: lockfile::FileLock,
    file: Mutex<RetirementFile>,
}

impl RetirementStore {
    pub fn path_under_store(store_dir: &Path) -> PathBuf {
        store_dir.join("control").join(FILE_NAME)
    }

    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        let control = crate::native::control_dir(store_dir)?;
        let path = control.join(FILE_NAME);
        let held = lockfile::exclusive(&lockfile::sibling(&path, ".lock"), true)?;
        let file = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<RetirementFile>(&bytes)
                .context("decode resident retirement store")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => RetirementFile::default(),
            Err(error) => return Err(error.into()),
        };
        validate_file(&file)?;
        Ok(Self {
            path,
            _lock: held,
            file: Mutex::new(file),
        })
    }

    /// Writes the permanent `Retiring` tombstone and returns the record.
    /// Repeating a retirement returns the existing record and never resets its
    /// recorded progress.
    pub fn begin_retirement(
        &mut self,
        model_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        if model_id.is_empty() {
            bail!("retirement requires a resident id");
        }
        let mut file = self.file.lock().expect("retirement store");
        if let Some(existing) = file
            .retirements
            .iter()
            .find(|record| record.model_id == model_id)
        {
            return Ok(existing.clone());
        }
        let mut candidate = file.clone();
        let record = RetirementRecord {
            model_id: model_id.into(),
            phase: RetirementPhase::Retiring,
            history: vec![RetirementTransition {
                phase: RetirementPhase::Retiring,
                at_ms,
            }],
            trace_deletion_revision: None,
        };
        candidate.retirements.push(record.clone());
        save(&self.path, &candidate)?;
        *file = candidate;
        Ok(record)
    }

    /// Writes several independent tombstones in one file replacement. After
    /// a crash, recovery reads one ordinary `Retiring` record per resident and
    /// can finish any subset of them.
    pub(crate) fn begin_retirements(
        &mut self,
        model_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("retirement store");
        let mut candidate = file.clone();
        let mut changed = false;
        for model_id in model_ids {
            if model_id.is_empty() {
                bail!("retirement requires a resident id");
            }
            if candidate
                .retirements
                .iter()
                .any(|record| record.model_id == *model_id)
            {
                continue;
            }
            candidate.retirements.push(RetirementRecord {
                model_id: model_id.clone(),
                phase: RetirementPhase::Retiring,
                history: vec![RetirementTransition {
                    phase: RetirementPhase::Retiring,
                    at_ms,
                }],
                trace_deletion_revision: None,
            });
            changed = true;
        }
        if changed {
            save(&self.path, &candidate)?;
            *file = candidate;
        }
        Ok(())
    }

    pub fn get(&self, model_id: &str) -> anyhow::Result<Option<RetirementRecord>> {
        Ok(self
            .file
            .lock()
            .expect("retirement store")
            .retirements
            .iter()
            .find(|record| record.model_id == model_id)
            .cloned())
    }

    /// A copy of the durable retirement records, for startup reconciliation.
    pub fn records(&self) -> Vec<RetirementRecord> {
        self.file
            .lock()
            .expect("retirement store")
            .retirements
            .clone()
    }

    /// The next phase a caller may record, and only after it has confirmed
    /// that phase's retirement effect.
    pub fn next_phase(&self, model_id: &str) -> anyhow::Result<Option<RetirementPhase>> {
        let file = self.file.lock().expect("retirement store");
        let record = file
            .retirements
            .iter()
            .find(|record| record.model_id == model_id)
            .with_context(|| format!("resident {model_id} has no retirement tombstone"))?;
        Ok(next_phase(record.phase))
    }

    pub fn advance(
        &mut self,
        model_id: &str,
        completed_phase: RetirementPhase,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        if completed_phase == RetirementPhase::TraceDeleted {
            bail!("TraceDeleted requires durable surviving-projection evidence");
        }
        let mut file = self.file.lock().expect("retirement store");
        let mut candidate = file.clone();
        let record = candidate
            .retirements
            .iter_mut()
            .find(|record| record.model_id == model_id)
            .with_context(|| format!("resident {model_id} has no retirement tombstone"))?;
        if record.phase == completed_phase {
            return Ok(record.clone());
        }
        if next_phase(record.phase) != Some(completed_phase) {
            bail!(
                "retirement phase {:?} cannot advance directly to {:?}",
                record.phase,
                completed_phase
            );
        }
        record.phase = completed_phase;
        record.history.push(RetirementTransition {
            phase: completed_phase,
            at_ms,
        });
        let result = record.clone();
        save(&self.path, &candidate)?;
        *file = candidate;
        Ok(result)
    }

    pub(crate) fn advance_many(
        &mut self,
        model_ids: &[String],
        completed_phase: RetirementPhase,
        at_ms: u64,
    ) -> anyhow::Result<()> {
        if completed_phase == RetirementPhase::TraceDeleted {
            bail!("TraceDeleted requires durable surviving-projection evidence");
        }
        let mut file = self.file.lock().expect("retirement store");
        let mut candidate = file.clone();
        let mut changed = false;
        for model_id in model_ids {
            let record = candidate
                .retirements
                .iter_mut()
                .find(|record| record.model_id == *model_id)
                .with_context(|| format!("resident {model_id} has no retirement tombstone"))?;
            if record.phase == completed_phase {
                continue;
            }
            if next_phase(record.phase) != Some(completed_phase) {
                bail!(
                    "retirement phase {:?} cannot advance directly to {:?}",
                    record.phase,
                    completed_phase
                );
            }
            record.phase = completed_phase;
            record.history.push(RetirementTransition {
                phase: completed_phase,
                at_ms,
            });
            changed = true;
        }
        if changed {
            save(&self.path, &candidate)?;
            *file = candidate;
        }
        Ok(())
    }

    /// Records `TraceDeleted` only with a `TraceDeletionReady` token, which the
    /// message journal issues once it is fully retired and every surviving
    /// projection's receipt is durable.
    pub fn advance_trace_deleted(
        &mut self,
        model_id: &str,
        evidence: &TraceDeletionReady,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        if !self
            .path
            .parent()
            .is_some_and(|control_dir| evidence.applies_to(model_id, control_dir))
        {
            bail!("trace-deletion evidence does not match this resident");
        }
        let revision = evidence.journal_revision().to_owned();
        let mut file = self.file.lock().expect("retirement store");
        let mut candidate = file.clone();
        let record = candidate
            .retirements
            .iter_mut()
            .find(|record| record.model_id == model_id)
            .with_context(|| format!("resident {model_id} has no retirement tombstone"))?;
        if record.phase == RetirementPhase::TraceDeleted {
            if record.trace_deletion_revision.as_deref() == Some(&revision) {
                return Ok(record.clone());
            }
            bail!("TraceDeleted was recorded with different projection evidence");
        }
        if next_phase(record.phase) != Some(RetirementPhase::TraceDeleted) {
            bail!(
                "retirement phase {:?} cannot advance to TraceDeleted",
                record.phase
            );
        }
        record.phase = RetirementPhase::TraceDeleted;
        record.trace_deletion_revision = Some(revision);
        record.history.push(RetirementTransition {
            phase: RetirementPhase::TraceDeleted,
            at_ms,
        });
        let result = record.clone();
        save(&self.path, &candidate)?;
        *file = candidate;
        Ok(result)
    }

    pub(crate) fn advance_trace_deleted_many(
        &mut self,
        evidence: &[(String, TraceDeletionReady)],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("retirement store");
        let mut candidate = file.clone();
        let mut changed = false;
        for (model_id, proof) in evidence {
            if !self
                .path
                .parent()
                .is_some_and(|control_dir| proof.applies_to(model_id, control_dir))
            {
                bail!("trace-deletion evidence does not match this resident");
            }
            let revision = proof.journal_revision();
            let record = candidate
                .retirements
                .iter_mut()
                .find(|record| record.model_id == *model_id)
                .with_context(|| format!("resident {model_id} has no retirement tombstone"))?;
            if record.phase == RetirementPhase::TraceDeleted {
                if record.trace_deletion_revision.as_deref() != Some(revision) {
                    bail!("TraceDeleted was recorded with different projection evidence");
                }
                continue;
            }
            if next_phase(record.phase) != Some(RetirementPhase::TraceDeleted) {
                bail!(
                    "retirement phase {:?} cannot advance to TraceDeleted",
                    record.phase
                );
            }
            record.phase = RetirementPhase::TraceDeleted;
            record.trace_deletion_revision = Some(revision.to_owned());
            record.history.push(RetirementTransition {
                phase: RetirementPhase::TraceDeleted,
                at_ms,
            });
            changed = true;
        }
        if changed {
            save(&self.path, &candidate)?;
            *file = candidate;
        }
        Ok(())
    }

    /// Returns false while any tombstone exists for the resident, at every
    /// phase including `Forgotten`, so late events and acknowledgements cannot
    /// recreate its state.
    pub fn permits_state_recreation(&self, model_id: &str) -> anyhow::Result<bool> {
        Ok(!self
            .file
            .lock()
            .expect("retirement store")
            .retirements
            .iter()
            .any(|record| record.model_id == model_id))
    }
}

fn next_phase(current: RetirementPhase) -> Option<RetirementPhase> {
    match current {
        RetirementPhase::Retiring => Some(RetirementPhase::ControlRetired),
        RetirementPhase::ControlRetired => Some(RetirementPhase::TraceDeleted),
        RetirementPhase::TraceDeleted => Some(RetirementPhase::RegistryRemoved),
        RetirementPhase::RegistryRemoved => Some(RetirementPhase::Forgotten),
        RetirementPhase::Forgotten => None,
    }
}

fn validate_file(file: &RetirementFile) -> anyhow::Result<()> {
    if file.version != FILE_VERSION {
        bail!(
            "unsupported resident retirement store version {}",
            file.version
        );
    }
    let mut ids = HashSet::new();
    for record in &file.retirements {
        let history_is_valid = record
            .history
            .first()
            .is_some_and(|first| first.phase == RetirementPhase::Retiring)
            && record
                .history
                .windows(2)
                .all(|pair| next_phase(pair[0].phase) == Some(pair[1].phase))
            && record
                .history
                .last()
                .is_some_and(|last| last.phase == record.phase);
        let trace_was_deleted = record.history.iter().any(|transition| {
            matches!(
                transition.phase,
                RetirementPhase::TraceDeleted
                    | RetirementPhase::RegistryRemoved
                    | RetirementPhase::Forgotten
            )
        });
        let evidence_is_valid = match &record.trace_deletion_revision {
            Some(revision) => {
                revision.len() == 64 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
            }
            None => false,
        };
        if record.model_id.is_empty()
            || !ids.insert(record.model_id.as_str())
            || !history_is_valid
            || trace_was_deleted != evidence_is_valid
        {
            bail!("invalid or ambiguous resident retirement history");
        }
    }
    Ok(())
}

fn save(path: &Path, file: &RetirementFile) -> anyhow::Result<()> {
    validate_file(file)?;
    let text = serde_json::to_string(file)?;
    lockfile::write_replacing(path, &text)?;
    Ok(())
}

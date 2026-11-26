//! Durable storage for the questions residents are blocked on.
//!
//! A resident is a transient unit in the operator's own systemd manager,
//! separate from the control plane's service. Restarting the control plane,
//! which the documented code-update path does, stops no resident, and the shim
//! treats a closed adapter socket as non-fatal. A harness blocked on
//! `can_use_tool` when the control plane goes down is therefore still blocked
//! when it returns, and only a control response written to its stdin releases
//! it. If the pending set were held only in memory it would be empty after
//! that restart: the phone would replay the card from the trace, its answer
//! would be refused because no request matches, and the resident would wait
//! indefinitely with no expiry left to release it.
//!
//! The file is written beside the registry under the same rules: an exclusive
//! lock on a sibling lockfile held for the whole read-modify-write, and an
//! atomic, owner-only replacement.
//!
//! `asked_at` is wall-clock milliseconds, which makes reloading safe: the
//! `APPROVAL_EXPIRY` window is measured from when the resident asked, so a
//! restart or a reboot neither resets nor loses it.

use crate::approval::ApprovalRequest;
use crate::lockfile::{self, FileLock};
use proto::action::ApprovalTargetKind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One pending question as stored on disk.
///
/// The file is a list rather than a map keyed by `(model_id, request_id)`,
/// because a JSON key must be a string. A joined key would have to be split by
/// every reader, on a separator that either half might contain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingRecord {
    pub model_id: String,
    pub request_id: String,
    /// When the resident asked, in milliseconds since the epoch.
    pub asked_at: u64,
    pub request: ApprovalRequest,
    /// The signed response subtype that may answer this record. Files
    /// written before the field existed lack it, and all their records were
    /// harness permission requests, which is the default.
    #[serde(default)]
    pub target_kind: ApprovalTargetKind,
    /// A write-grant request's stable operation id, stored apart from the
    /// presentation fields. Harness permission records leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// The facts a write grant is decided from, stored apart from the card.
    /// The rendered card is explanatory text and is never what a grant is
    /// decided from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_grant: Option<PendingWriteGrant>,
}

/// The fields that bind a pending write grant to what is approved. It refuses
/// unknown fields. The reason, scope and consequence text shown on the card
/// is deliberately not stored here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingWriteGrant {
    pub operation_id: String,
    pub owner_id: String,
    pub owner_generation: String,
    pub requested_root: PathBuf,
    pub effective_revision: String,
    pub desired_revision: String,
    pub approved_readonly_pins: Vec<PathBuf>,
    pub permanent_exclusions: Vec<PathBuf>,
    pub warnings: Vec<crate::grant::GrantWarning>,
    pub harness: proto::harness::Harness,
    pub resumable_session: String,
}

/// A sibling of the registry, in the directory the daemon already creates for
/// it.
pub fn path_beside(registry_path: &Path) -> PathBuf {
    lockfile::sibling(registry_path, ".approvals")
}

/// The pending set on disk, held under an exclusive lock for as long as this
/// value lives, as `Registry` is. Load, replace and drop it in one short scope,
/// because another writer may be waiting for the lock.
pub struct PendingStore {
    path: PathBuf,
    records: Vec<PendingRecord>,
    /// Excludes every other writer until this value is dropped.
    _lock: FileLock,
}

impl PendingStore {
    /// Blocks until no other writer holds the file, then reads it.
    ///
    /// A file that cannot be parsed is read as empty instead of failing the
    /// load, and the loss is logged. Failing would stop the control plane from
    /// starting, which is worse than losing the pending set: the stored set
    /// only improves on starting empty.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        let lock = lockfile::exclusive(&lockfile::sibling(path, ".lock"), true)?;
        let records: Vec<PendingRecord> = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "the held approval requests could not be read; \
                     starting from none, so anything still blocked expires rather than resolving"
                );
                Vec::new()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(anyhow::Error::from(e)),
        };
        Ok(Self {
            path: path.to_path_buf(),
            records,
            _lock: lock,
        })
    }

    pub fn records(&self) -> &[PendingRecord] {
        &self.records
    }

    /// Writes `records` in place of whatever was there.
    ///
    /// It replaces the whole file rather than merging. The daemon's in-memory
    /// map is authoritative for what a resident is blocked on, since only the
    /// daemon can answer a request, and this file is a copy of it. A merge from
    /// a stale reader could restore a request already answered, and answering
    /// it would write a second control response to a harness that has
    /// continued.
    pub fn replace(&mut self, records: Vec<PendingRecord>) -> anyhow::Result<()> {
        let text = serde_json::to_string_pretty(&records)?;
        lockfile::write_replacing(&self.path, &text)?;
        self.records = records;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::ApprovalCard;

    fn record(model_id: &str, request_id: &str) -> PendingRecord {
        PendingRecord {
            model_id: model_id.into(),
            request_id: request_id.into(),
            asked_at: 1234,
            request: ApprovalRequest {
                request_id: request_id.into(),
                tool_use_id: Some("t1".into()),
                tool_name: "Bash".into(),
                display_name: "Bash".into(),
                description: Some("Say hi".into()),
                reason: Some("rule".into()),
                card: ApprovalCard::Permission {
                    input: serde_json::json!({ "command": "echo hi" }),
                },
                suggestions: vec![serde_json::json!({ "type": "setMode" })],
                input: serde_json::json!({ "command": "echo hi" }),
            },
            target_kind: ApprovalTargetKind::HarnessPermission,
            operation_id: None,
            write_grant: None,
        }
    }

    #[test]
    fn a_held_request_survives_the_process_that_took_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = path_beside(&tmp.path().join("registry.json"));
        {
            let mut store = PendingStore::load_or_create(&path).unwrap();
            assert!(store.records().is_empty());
            store.replace(vec![record("tunel-abcd", "r1")]).unwrap();
        }
        let store = PendingStore::load_or_create(&path).unwrap();
        // The whole request round-trips, not just its id: the phone's card is
        // rebuilt from it, and an allow returns its input to the harness.
        assert_eq!(store.records(), [record("tunel-abcd", "r1")]);
    }

    /// A control plane that starts without the stored requests is better than
    /// one that does not start: the lost requests expire after
    /// `APPROVAL_EXPIRY`, while a daemon that does not run answers nothing and
    /// leaves the kill switch unavailable.
    #[test]
    fn an_unreadable_file_loads_as_empty_rather_than_refusing_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let path = path_beside(&tmp.path().join("registry.json"));
        std::fs::write(&path, "{ not json").unwrap();
        let store = PendingStore::load_or_create(&path).expect("a store, not a failure");
        assert!(store.records().is_empty());
    }

    /// The file holds every tool input a resident is blocked on, which is as
    /// sensitive as the registry beside it.
    #[test]
    fn the_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let path = path_beside(&tmp.path().join("registry.json"));
        let mut store = PendingStore::load_or_create(&path).unwrap();
        store.replace(vec![record("tunel-abcd", "r1")]).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "mode was {:o}", mode & 0o777);
    }
}

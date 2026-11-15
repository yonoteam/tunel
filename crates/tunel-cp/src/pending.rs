//! Durable storage for the questions residents are blocked on.
//!
//! A resident is a transient unit in the operator's own manager, independent of
//! the control plane's own service: restarting the control plane — which the
//! documented code-update path does — does not stop a single resident, and the
//! shim is written so that a closed adapter socket is never fatal. So a harness
//! blocked on `can_use_tool` when the control plane goes down is still blocked
//! when it comes back, and the only thing that can release it is a control
//! response written to its stdin. Held only in memory, the pending set is empty
//! after that restart: the phone would replay the card from the trace, its tap
//! would be answered "there is nothing to answer here", and the resident would
//! wait forever with nothing left to expire it.
//!
//! Written beside the registry, under the same discipline: an exclusive lock on
//! a sibling lockfile held for the whole read-modify-write, and a replacement
//! that is atomic and owner-only.
//!
//! `asked_at` is wall-clock milliseconds, which is what makes reloading safe:
//! the fifteen-minute window is measured from when the resident asked, so it
//! survives a restart — and a reboot — without being restarted or lost.

use crate::approval::ApprovalRequest;
use crate::lockfile::{self, FileLock};
use proto::action::ApprovalTargetKind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One held question, as it survives the process that took it.
///
/// A list rather than a map keyed by `(model_id, request_id)`, because JSON has
/// no key but a string and a joined one would have to be split back apart by
/// every reader — on a separator that either of the two halves might contain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingRecord {
    pub model_id: String,
    pub request_id: String,
    /// When the resident asked, in ms since the epoch.
    pub asked_at: u64,
    pub request: ApprovalRequest,
    /// The signed response subtype that may answer this durable record.
    /// Missing on older mirrors, which were harness permission requests.
    #[serde(default)]
    pub target_kind: ApprovalTargetKind,
    /// Write-grant requests bind their stable operation id independently of
    /// presentation fields. Harness permission records leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// Authority facts are stored separately from the card projection. A
    /// rendered card is explanatory UI, never the source of grant authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_grant: Option<PendingWriteGrant>,
}

/// Closed authority binding for a pre-approval write grant. Presentation-only
/// reason/scope/consequence text is intentionally absent.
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

/// The file that holds them: a sibling of the registry, in the same directory
/// the daemon already creates for it.
pub fn path_beside(registry_path: &Path) -> PathBuf {
    lockfile::sibling(registry_path, ".approvals")
}

/// The pending set on disk, held under an exclusive lock for as long as this
/// value lives — exactly as `Registry` is. Load, replace and drop it as one
/// unit and no longer: another writer may be waiting on it.
pub struct PendingStore {
    path: PathBuf,
    records: Vec<PendingRecord>,
    /// Excludes every other writer until this value is dropped.
    _lock: FileLock,
}

impl PendingStore {
    /// Blocks until no other writer holds the file, then reads it.
    ///
    /// A file that cannot be parsed is read as empty rather than failing the
    /// load. The alternative is a control plane that will not start, and the
    /// state being recovered is a best-effort improvement on the empty set this
    /// replaced: refusing to run because of it would be a worse outcome than
    /// the defect it exists to fix. The loss is logged, not silent.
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
    /// A whole-file replacement rather than a merge: the daemon's in-memory map
    /// is the authority for what a resident is blocked on — it is the only
    /// thing that can actually answer one — and this file is its projection.
    /// Merging would let a stale reader resurrect a request that has already
    /// been answered, which is a second control response written into a harness
    /// that has moved on.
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
        // The whole request, not just its id: the card the phone draws is
        // rebuilt from this, and the input is what an allow hands back to the
        // harness.
        assert_eq!(store.records(), [record("tunel-abcd", "r1")]);
    }

    /// A control plane that will not start is worse than one that starts having
    /// forgotten what was held: the forgotten requests expire on their own
    /// fifteen-minute clock, where a daemon that refuses to run answers nothing
    /// at all and takes the kill switch with it.
    #[test]
    fn an_unreadable_file_loads_as_empty_rather_than_refusing_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let path = path_beside(&tmp.path().join("registry.json"));
        std::fs::write(&path, "{ not json").unwrap();
        let store = PendingStore::load_or_create(&path).expect("a store, not a failure");
        assert!(store.records().is_empty());
    }

    /// The file names every tool input a resident is blocked on, which is as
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

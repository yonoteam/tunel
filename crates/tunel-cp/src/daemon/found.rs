//! Claude Code processes that a resident started with a shell command: listing
//! them on the activity map, and serving their conversations.
//!
//! **Display only, end to end.** A found row is never a registry record (the
//! registry refuses that origin), carries no control, and is rebuilt from
//! `/proc` on every sweep. The list is held in memory on `Trace` and merged
//! into the map when the map is sent, like a context reading. After a restart
//! the list is empty until the next sweep finds the processes again.
//!
//! **A transcript request re-checks identity when it arrives**, not from the
//! cached list. The list can be a whole `RECONCILE_INTERVAL` old, and in that
//! time the process may have exited and its pid been reused, or its resident
//! may have stopped. So the owner's record must still be running, the pid
//! must still be in the owner's unit, and the pid's start time must still
//! equal the one in the row's id. If any check fails the answer is `gone`.
//! Only then are the argv and environment values read from the cached entry,
//! which no later process can have changed for that pid and start time.
//!
//! The answer is a [`CpToTun::Direct`] with `seq: 0`, like a read's: sent to
//! one device and never stored. It runs on a worker slot because the lookup
//! lists the harness's projects directory and the phone repeats the request
//! every few seconds while the conversation is open.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::frame::{Frame, PROTO_V};
use proto::link::CpToTun;
use proto::payload::{
    ExecutionKind, FoundTranscript, ModelRow, NativeCapabilities, NativeState,
    ResidentCapabilities, ResidentOrigin, ServerPayload as _, FOUND_TRANSCRIPT,
};

use crate::found::{
    found_id, found_in_unit, parse_found_id, start_time, FoundProcess, TranscriptMode,
};
use crate::registry::ResidentState;

use super::transcript::{found_page, open_found_transcript, PageCursor};
use super::Cp;

/// The environment variable from which a debug build reads an additional
/// found-process scan interval, in milliseconds, besides the sweep's own.
/// Test-only, like the other `TUNEL_TEST_*` switches: a release build never
/// reads it and scans only with the sweep. It lets the walkthrough observe a
/// row appear and disappear without waiting a whole `RECONCILE_INTERVAL` per
/// step.
pub const TEST_ONLY_FOUND_SCAN_MS_ENV: &str = "TUNEL_TEST_ONLY_FOUND_SCAN_MS";

/// The environment variable from which a debug build reads the harness's
/// projects directory instead of `~/.claude/projects`. Test-only, so that a
/// story never reads the operator's own transcripts.
pub const TEST_ONLY_CLAUDE_PROJECTS_ENV: &str = "TUNEL_TEST_ONLY_CLAUDE_PROJECTS_DIR";

/// Where a found process is read from and where its transcript is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundScanConfig {
    /// `/proc`, or a tree with its layout written by a test.
    pub proc_root: PathBuf,
    /// `~/.claude/projects`, the directory that holds every transcript saved
    /// at the default location.
    pub projects_dir: PathBuf,
}

impl FoundScanConfig {
    /// The real `/proc` and the operator's projects directory, which a debug
    /// build may relocate with [`TEST_ONLY_CLAUDE_PROJECTS_ENV`].
    pub(crate) fn for_control_plane(home: &Path) -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            projects_dir: projects_dir_for(
                cfg!(debug_assertions),
                std::env::var_os(TEST_ONLY_CLAUDE_PROJECTS_ENV).as_deref(),
                home,
            ),
        }
    }
}

/// `~/.claude/projects`, unless this is a debug build and `raw` (the value of
/// [`TEST_ONLY_CLAUDE_PROJECTS_ENV`]) names an absolute path. Takes the build
/// kind as an argument, so a test in either build covers both results.
pub fn projects_dir_for(debug_build: bool, raw: Option<&std::ffi::OsStr>, home: &Path) -> PathBuf {
    raw.filter(|_| debug_build)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".claude/projects"))
}

/// The additional scan interval of a debug build, or `None` when only the
/// sweep scans. `raw` is the value of [`TEST_ONLY_FOUND_SCAN_MS_ENV`], and
/// anything but a positive whole number of milliseconds is ignored. Takes the
/// build kind as an argument for the same reason as [`projects_dir_for`].
pub fn found_scan_every(debug_build: bool, raw: Option<&str>) -> Option<Duration> {
    if !debug_build {
        return None;
    }
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

/// How many serialized record bytes one page may carry.
///
/// [`crate::store::MAX_DELIVER_BYTES`] less the serialized size of the
/// widest answer that carries no record: a `model_id` at
/// [`crate::read::MAX_STAMPED_BYTES`], a nonce of the widest length `tunneld`
/// accepts (the same width), every offset at `u64::MAX`, wrapped in its frame
/// with every envelope number at `u64::MAX` too. A page counts each record's
/// serialized length plus one for the separator against the budget, so a page
/// within the budget always fits in one link frame, whatever identifiers it
/// carries.
pub(crate) fn found_record_budget() -> usize {
    let widest = "m".repeat(crate::read::MAX_STAMPED_BYTES);
    let empty = FoundTranscript {
        model_id: widest.clone(),
        records: Vec::new(),
        from: u64::MAX,
        end: u64::MAX,
        size: u64::MAX,
        too_large: Some(u64::MAX),
        refused: None,
        nonce: Some(widest.clone()),
    };
    let frame = Frame {
        v: PROTO_V,
        channel: format!("trace/{widest}"),
        model_id: Some(widest),
        seq: u64::MAX,
        ts: u64::MAX,
        kind: FOUND_TRANSCRIPT.to_string(),
        content_type: "application/json".to_string(),
        body: Some(empty.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    };
    let envelope = serde_json::to_string(&frame).map_or(usize::MAX, |s| s.len());
    crate::store::MAX_DELIVER_BYTES.saturating_sub(envelope)
}

/// The row shown for a found process, under the row of the resident in whose
/// unit it was found.
///
/// Shaped like a native child's row, so the app's existing read-only rendering
/// applies, with every capability false because a found process accepts no
/// control. The workspace fields are copied from the owner for grouping, as
/// for a native child. The name is the last component of the process's
/// working directory, and absent when that could not be read.
pub(crate) fn found_row(owner: &ModelRow, p: &FoundProcess) -> ModelRow {
    ModelRow {
        id: found_id(&owner.id, p),
        state: NativeState::Running.as_wire().to_string(),
        last_activity: owner.last_activity,
        dir: owner.dir.clone(),
        created_at: owner.created_at,
        name: p
            .cwd
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned()),
        workspace_id: owner.workspace_id.clone(),
        workspace_label: owner.workspace_label.clone(),
        parent_id: Some(owner.id.clone()),
        origin: Some(ResidentOrigin::Found),
        capabilities: Some(ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        }),
        execution_kind: Some(ExecutionKind::Native),
        execution_owner_id: Some(owner.id.clone()),
        authority_owner_id: Some(owner.id.clone()),
        // Left unset: the process was in the unit when scanned, which is not
        // the harness contract that `owner-unit` asserts.
        execution_scope: None,
        native_state: Some(NativeState::Running),
        native_task_label: None,
        native_generation: None,
        native_capabilities: Some(NativeCapabilities {
            direct_input: false,
            cooperative_cancel: false,
            context_usage: false,
            model_selection: false,
            compaction: false,
            file_root: false,
        }),
        reason: None,
        pending_approvals: None,
        harness: proto::harness::Harness::ClaudeCode,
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

/// Where a device asked a page of a found conversation to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FoundAsk {
    Page(PageCursor),
    /// `before` and `after` together, or either one not a byte count. The
    /// request has no single answer and is refused without reading anything.
    Malformed,
}

impl FoundAsk {
    pub(crate) fn from_body(body: Option<&serde_json::Value>) -> Self {
        let field = |name: &str| match body.and_then(|b| b.get(name)) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or(()),
        };
        match (field("before"), field("after")) {
            (Ok(None), Ok(None)) => Self::Page(PageCursor::Tail),
            (Ok(Some(at)), Ok(None)) => Self::Page(PageCursor::Before(at)),
            (Ok(None), Ok(Some(at))) => Self::Page(PageCursor::After(at)),
            _ => Self::Malformed,
        }
    }
}

pub(crate) fn found_transcript_frame(answer: FoundTranscript) -> Frame {
    let model_id = answer.model_id.clone();
    super::frame(
        "control",
        (!model_id.is_empty()).then_some(model_id.as_str()),
        FOUND_TRANSCRIPT,
        answer.to_body(),
    )
}

/// A refusal whose word must be one of `FOUND_TRANSCRIPT_REFUSALS`.
pub(crate) fn refused_found_transcript(
    model_id: &str,
    nonce: Option<&str>,
    word: &str,
) -> FoundTranscript {
    debug_assert!(proto::payload::FOUND_TRANSCRIPT_REFUSALS.contains(&word));
    FoundTranscript {
        model_id: model_id.to_string(),
        records: Vec::new(),
        from: 0,
        end: 0,
        size: 0,
        too_large: None,
        refused: Some(word.to_string()),
        nonce: nonce.map(str::to_string),
    }
}

impl Cp {
    /// Lists the Claude Code processes in every running resident's unit,
    /// merges the list into the activity map and publishes the map when the
    /// list changed. Returns whether it changed.
    ///
    /// Runs on the reconcile thread after the sweep, at the sweep's interval
    /// and never the heartbeat's, because it reads `/proc` for a few pids per
    /// unit and queries the launcher once per resident. That costs one
    /// `systemctl show` per running resident per pass, each bounded by the
    /// launcher's `PEER_CHECK_DEADLINE`, all off the heartbeat thread. A unit
    /// the launcher cannot describe shows no found rows, rather than keeping
    /// rows no scan has confirmed since.
    pub(crate) fn refresh_found_processes(&self) -> bool {
        let owners = match self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|r| {
                    r.state == ResidentState::Running
                        && r.execution.kind == ExecutionKind::Independent
                })
                .map(|r| r.model_id.clone())
                .collect::<Vec<_>>())
        }) {
            Ok(owners) => owners,
            Err(err) => {
                tracing::warn!(error = %err, "could not read the registry to look for found Claude Code processes");
                return false;
            }
        };
        let proc_root = self.found_scan.proc_root.clone();
        let mut lists = BTreeMap::new();
        for owner in owners {
            let unit = crate::launcher::unit_for(&owner);
            let Some((main, pids)) = self.launcher.unit_processes(&unit) else {
                continue;
            };
            let found = found_in_unit(&proc_root, &pids, main);
            if !found.is_empty() {
                lists.insert(owner, found);
            }
        }
        if !self.trace.note_found(lists) {
            return false;
        }
        self.publish_models_now();
        true
    }

    /// Answers one `found_transcript` request with exactly one direct frame,
    /// refusals included, because the screen the phone opened waits for it.
    pub(crate) fn serve_found_transcript(
        &self,
        device_id: String,
        model_id: String,
        ask: FoundAsk,
        nonce: Option<String>,
    ) {
        let answer = self.answer_found_transcript(&model_id, ask, nonce.as_deref());
        self.queue(CpToTun::Direct {
            device_id,
            frame: found_transcript_frame(answer),
        });
    }

    fn answer_found_transcript(
        &self,
        model_id: &str,
        ask: FoundAsk,
        nonce: Option<&str>,
    ) -> FoundTranscript {
        let refuse = |word| refused_found_transcript(model_id, nonce, word);
        let FoundAsk::Page(cursor) = ask else {
            return refuse("unreadable");
        };
        let Some(entry) = self.live_found_entry(model_id) else {
            return refuse("gone");
        };
        // A run that saves no transcript is reported as `not_saved`, which is
        // more accurate than a missing session id.
        if entry.mode != TranscriptMode::Default {
            return refuse("not_saved");
        }
        let Some(uuid) = entry.session_uuid.as_deref() else {
            return refuse("no_session_id");
        };
        let Some(cwd) = entry.cwd.as_deref() else {
            return refuse("unreadable");
        };
        let projects = self.found_scan.projects_dir.clone();
        let file = match open_found_transcript(&projects, uuid) {
            Ok(Some(file)) => file,
            Ok(None) => return refuse("no_transcript_yet"),
            Err(why) => {
                tracing::warn!(model_id, %why, "a found session's transcript could not be opened");
                return refuse("unreadable");
            }
        };
        match found_page(&file, cursor, found_record_budget(), cwd) {
            Ok(Some(page)) => FoundTranscript {
                model_id: model_id.to_string(),
                records: page.records,
                from: page.from,
                end: page.end,
                size: page.size,
                too_large: (page.too_large > 0).then_some(page.too_large),
                refused: None,
                nonce: nonce.map(str::to_string),
            },
            Ok(None) => refuse("no_transcript_yet"),
            Err(why) => {
                tracing::warn!(model_id, %why, "a found session's transcript could not be read");
                refuse("unreadable")
            }
        }
    }

    /// The cached entry for a found row's id, returned only if the live system
    /// shows the process is still the one the id names: the owner's record is
    /// running, the pid is in the owner's unit, and its start time equals the
    /// id's. Otherwise `None`. Its `cwd` is the process's working directory as
    /// `/proc` reports it now, not as the scan read it.
    fn live_found_entry(&self, model_id: &str) -> Option<FoundProcess> {
        let (owner, pid, start) = parse_found_id(model_id)?;
        let running = self
            .registry
            .with(|registry| {
                Ok(registry.get(owner).is_some_and(|r| {
                    r.state == ResidentState::Running
                        && r.execution.kind == ExecutionKind::Independent
                }))
            })
            .unwrap_or(false);
        if !running {
            return None;
        }
        let (_, pids) = self
            .launcher
            .unit_processes(&crate::launcher::unit_for(owner))?;
        if !pids.contains(&pid) {
            return None;
        }
        let proc_root = self.found_scan.proc_root.clone();
        if start_time(&proc_root, pid)? != start {
            return None;
        }
        let mut entry = self.trace.found_entry(owner, pid, start)?;
        // The transcript was started in the process's own working directory,
        // read now rather than at the scan. If it cannot be read now it is
        // `None`, and the request is answered `unreadable`.
        let cwd = std::fs::read_link(proc_root.join(pid.to_string()).join("cwd")).ok();
        // The cwd was read after the first start-time check, so the check is
        // repeated: a cwd read from a process that reused the pid is
        // discarded.
        if start_time(&proc_root, pid)? != start {
            return None;
        }
        entry.cwd = cwd;
        Some(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Quantity: the projects directory each build reads.
    #[test]
    fn only_a_debug_build_moves_the_projects_directory() {
        let home = Path::new("/home/op");
        let elsewhere = std::ffi::OsStr::new("/tmp-like/projects");
        assert_eq!(
            projects_dir_for(true, Some(elsewhere), home),
            PathBuf::from("/tmp-like/projects")
        );
        assert_eq!(
            projects_dir_for(false, Some(elsewhere), home),
            PathBuf::from("/home/op/.claude/projects")
        );
        assert_eq!(
            projects_dir_for(true, Some(std::ffi::OsStr::new("relative")), home),
            PathBuf::from("/home/op/.claude/projects")
        );
        assert_eq!(
            projects_dir_for(true, None, home),
            PathBuf::from("/home/op/.claude/projects")
        );
    }

    // Quantity: the extra scan cadence each build runs at.
    #[test]
    fn only_a_debug_build_scans_at_a_test_cadence() {
        assert_eq!(
            found_scan_every(true, Some("200")),
            Some(Duration::from_millis(200))
        );
        assert_eq!(found_scan_every(false, Some("200")), None);
        assert_eq!(found_scan_every(true, Some("0")), None);
        assert_eq!(found_scan_every(true, Some("soon")), None);
        assert_eq!(found_scan_every(true, None), None);
    }

    // Quantity: the cursor each body shape asks for.
    #[test]
    fn before_and_after_together_ask_nothing() {
        use serde_json::json;
        let ask = |v: serde_json::Value| FoundAsk::from_body(Some(&v));
        assert_eq!(ask(json!({})), FoundAsk::Page(PageCursor::Tail));
        assert_eq!(FoundAsk::from_body(None), FoundAsk::Page(PageCursor::Tail));
        assert_eq!(
            ask(json!({"before": 10})),
            FoundAsk::Page(PageCursor::Before(10))
        );
        assert_eq!(
            ask(json!({"after": 10})),
            FoundAsk::Page(PageCursor::After(10))
        );
        assert_eq!(ask(json!({"before": 1, "after": 2})), FoundAsk::Malformed);
        assert_eq!(ask(json!({"before": "1"})), FoundAsk::Malformed);
        assert_eq!(ask(json!({"after": -1})), FoundAsk::Malformed);
    }
}

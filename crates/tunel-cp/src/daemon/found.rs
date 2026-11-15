//! Claude Code processes a resident started with a shell command: listing
//! them on the activity map, and answering for their conversations.
//!
//! **Display only, end to end.** A found row is never a registry record (the
//! registry refuses the origin outright), carries no control, and is rebuilt
//! from `/proc` on every sweep: the list lives in memory on `Trace`, folded
//! into the map on the way to the wire like a context reading, and a restart
//! simply forgets it until the next sweep finds the processes again.
//!
//! **A transcript answer re-checks identity at the moment it is asked**, not
//! from the cached list. The list can be a whole `RECONCILE_INTERVAL` old, and
//! in that time the process may have exited and its pid been handed to
//! something else, or its resident may have stopped. So the owner's record
//! must still be running, the pid must still be in the owner's unit, and the
//! pid's start time must still be the one the row's id names; any of those
//! failing is `gone`. Only then is the cached entry read for what argv and the
//! environment said, which no later process can have changed for that pid
//! and start time.
//!
//! The answer is a [`CpToTun::Direct`] with `seq: 0`, as a read's is: one
//! device, nothing stored. It runs on a worker slot because the lookup lists
//! the harness's projects directory and the phone asks again every few
//! seconds while the conversation is open.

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

/// The environment variable a debug build reads a found-process scan cadence
/// from, in milliseconds, on top of the sweep's own. Test-only, like the other
/// `TUNEL_TEST_*` switches: a release build never reads it, so the shipped
/// cadence is the sweep's whatever the environment says. It exists so the
/// walkthrough can see a row appear and disappear without waiting out a
/// whole `RECONCILE_INTERVAL` per step.
pub const TEST_ONLY_FOUND_SCAN_MS_ENV: &str = "TUNEL_TEST_ONLY_FOUND_SCAN_MS";

/// The environment variable a debug build reads the harness's projects
/// directory from, instead of `~/.claude/projects`. Test-only, for the same
/// reason: a story must never read the operator's own transcripts.
pub const TEST_ONLY_CLAUDE_PROJECTS_ENV: &str = "TUNEL_TEST_ONLY_CLAUDE_PROJECTS_DIR";

/// Where a found process is read from and where its transcript is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundScanConfig {
    /// `/proc`, or a tree a test wrote in its shape.
    pub proc_root: PathBuf,
    /// `~/.claude/projects`, the directory every default-location transcript
    /// is filed under.
    pub projects_dir: PathBuf,
}

impl FoundScanConfig {
    /// What a control plane uses: the real `/proc` and the operator's own
    /// projects directory, which a debug build may move with
    /// [`TEST_ONLY_CLAUDE_PROJECTS_ENV`].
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
/// [`TEST_ONLY_CLAUDE_PROJECTS_ENV`]) names an absolute path. Pure, so both
/// builds' answers are testable from either.
pub fn projects_dir_for(debug_build: bool, raw: Option<&std::ffi::OsStr>, home: &Path) -> PathBuf {
    raw.filter(|_| debug_build)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".claude/projects"))
}

/// The extra scan cadence a debug build runs at, or `None` for the sweep's
/// own alone. `raw` is the value of [`TEST_ONLY_FOUND_SCAN_MS_ENV`]; anything
/// but a positive whole number of milliseconds is ignored. Pure, for the
/// reason [`projects_dir_for`] is.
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
/// [`crate::read::MAX_STAMPED_BYTES`], a nonce as wide as `tunneld` lets
/// through (the same width), every offset at `u64::MAX`, wrapped in its frame
/// with every envelope number at `u64::MAX` too. A page fills its budget
/// counting each record's serialized length plus one for the separator, so a
/// page that fits the budget is a frame that fits the link, whatever is
/// stamped on it.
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

/// The row a found process is drawn as, under the row of the resident whose
/// unit it was found in.
///
/// Native-shaped, so the app's existing read-only drawing applies, and every
/// capability false: there is no control a found process can be given. The
/// workspace fields are the owner's, for grouping, as a native child's are;
/// the name is the process's own working directory, and absent where that
/// could not be read rather than guessed.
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
        // No claim either way: the process was in the unit when it was seen,
        // which is not the harness contract `owner-unit` is asserted from.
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
    /// `before` and `after` together, or either one not a byte count: a
    /// question with no single answer, refused without reading anything.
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

/// A found conversation's answer frame, page or refusal.
pub(crate) fn found_transcript_frame(answer: FoundTranscript) -> Frame {
    let model_id = answer.model_id.clone();
    super::frame(
        "control",
        (!model_id.is_empty()).then_some(model_id.as_str()),
        FOUND_TRANSCRIPT,
        answer.to_body(),
    )
}

/// A refusal in one of `FOUND_TRANSCRIPT_REFUSALS`' words.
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
    /// Lists the Claude Code processes in every running resident's unit and
    /// folds the list onto the activity map, publishing it when it changed.
    /// Answers whether it changed.
    ///
    /// On the reconcile thread, after the sweep: it reads `/proc` for a
    /// handful of pids per unit and asks the launcher once per resident, so it
    /// keeps the sweep's cadence and never the heartbeat's. Its cost is one
    /// `systemctl show` per running resident per pass, each bounded by the
    /// launcher's `PEER_CHECK_DEADLINE`, all of it off the heartbeat thread. A unit the
    /// launcher cannot describe shows no found rows, rather than holding on to
    /// rows nothing has seen since.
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
        let proc_root = self
            .found_scan
            .lock()
            .expect("found scan")
            .proc_root
            .clone();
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

    /// Answers one `found_transcript` ask. Always exactly one direct answer,
    /// refusals included: a screen the phone opened waits for it.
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
        // A run that saves nothing has no transcript to name, so that is the
        // truer answer than a missing session id.
        if entry.mode != TranscriptMode::Default {
            return refuse("not_saved");
        }
        let Some(uuid) = entry.session_uuid.as_deref() else {
            return refuse("no_session_id");
        };
        let Some(cwd) = entry.cwd.as_deref() else {
            return refuse("unreadable");
        };
        let projects = self
            .found_scan
            .lock()
            .expect("found scan")
            .projects_dir
            .clone();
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

    /// The cached entry for a found row's id, only if that process is still
    /// the one the id names, read from the live system: the owner's record is
    /// running, the pid is in the owner's unit, and its start time is the
    /// id's. `None` for anything else. Its `cwd` is the process's working
    /// directory as `/proc` reads it now, not as the scan read it.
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
        let proc_root = self
            .found_scan
            .lock()
            .expect("found scan")
            .proc_root
            .clone();
        if start_time(&proc_root, pid)? != start {
            return None;
        }
        let mut entry = self.trace.found_entry(owner, pid, start)?;
        // The directory the transcript must have been started in is the
        // process's own, read now rather than at the scan; one that cannot be
        // read now is none, which answers `unreadable`.
        let cwd = std::fs::read_link(proc_root.join(pid.to_string()).join("cwd")).ok();
        // Read after the start-time check, so confirm the pid still names the
        // same process: a cwd read from a successor describes nothing here.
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

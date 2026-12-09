//! Imports the conversation typed at a keyboard while the session ran outside
//! the tunnel.
//!
//! A session held outside the tunnel (stopped from the phone, continued with
//! `claude --resume` in a terminal, then picked up again) writes nothing to the
//! trace store during that period. The only record of the period is the
//! harness's own transcript, and this module reads it.
//!
//! Three properties constrain the code below.
//!
//! **The file belongs to another program.** Its format is outside this
//! project's control and can change without warning. Every step therefore
//! fails as "the transcript could not be read" and never produces a wrong
//! record: a line that does not parse is skipped and counted, a record whose
//! time cannot be read is skipped, and a transcript that cannot be found or
//! opened produces one note saying so instead of a reconstruction.
//!
//! **Every produced record is marked as imported.** Each carries
//! `"type": "imported"` on the wire, a kind of its own, not the kind of a
//! record the tunnel delivered live with a label added to the text. A reader
//! of the trace tells the two apart by one field.
//!
//! **The path is derived, never supplied.** It is built from the registry's
//! `session_id` and the resident's directory, and deliberately does not go
//! through `browse.rs`. That module checks device-supplied paths. Widening it
//! to also accept paths the control plane derived would give its containment
//! check a second meaning, which is how a bypass gets in.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::registry::ImportCursor;

/// The largest transcript the import reads.
///
/// No session is expected to reach it: the largest transcript observed when
/// the bound was set was under a hundred kilobytes. It exists because the read
/// happens while the resident's lifecycle gate is held, and an unbounded read
/// under that gate would also delay the resident's stop. A larger transcript
/// produces the unreadable note, the same result as any other unreadable
/// file.
pub(crate) const MAX_TRANSCRIPT_BYTES: u64 = 32 * 1024 * 1024;

/// The wire `type` of every record produced here, so live and imported
/// records are told apart by one field.
///
/// It is an enum with one variant and not a `&str`, because that field is the
/// whole distinction: a record built through these types cannot serialize as
/// a live record, whatever the other fields hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Imported,
}

/// Where the imported text came from. There is one value now. It is a field
/// because "imported" states only that the tunnel did not deliver the record
/// live, and a future import source need not be a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Terminal,
}

/// Marks a record as text typed by a person.
///
/// The `deliver_chat` path applies the same marker to typed text, so the phone uses one
/// authorship rule for live chat and imported transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Operator,
}

/// The record's author. A transcript's `user` records are of two kinds, text
/// a person typed and content the harness wrote back into its own
/// conversation, and [`HeldRecord::typed`] separates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    /// The wire word, written by a method as the lifecycle marks' subtypes
    /// are, because it is stored in a durable trace and read back later and
    /// must not change when a variant is renamed. A test checks that it equals
    /// the `Serialize` derive's output, since both produce the word.
    fn as_wire(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// The two boundary records an import can write to a trace, and the fields
/// each may carry.
///
/// The enum is internally tagged on `subtype`, so the type system enforces
/// which fields go with which boundary. `reason`, the note written in place of
/// the imported records, exists only on [`Boundary::Unreadable`].
/// `unreadable_lines`, the count of lines that did not parse in a transcript
/// that was read, exists only on [`Boundary::KeyboardResume`]. A boundary with
/// both would state that the transcript was and was not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum Boundary {
    /// The reconstructed boundary: the session continued at a keyboard from
    /// about this point. It is inferred from the transcript's timestamps, not
    /// observed by the tunnel, which is why it is an imported record and not a
    /// lifecycle mark.
    KeyboardResume {
        /// Lines that did not parse. The key is omitted when the count is
        /// zero, so a transcript read in full carries no count at all.
        #[serde(default, skip_serializing_if = "is_zero")]
        unreadable_lines: usize,
    },
    /// The transcript could not be found, opened or read, and this record
    /// says so in place of the imported records. `reason` is prose for the
    /// log and for an app that predates `cause`. `cause` is the closed word an
    /// app maps to its own sentence. A record written by an older control
    /// plane has no `cause`, and the key is omitted when there is none.
    Unreadable {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<UnreadableCause>,
    },
}

/// Why a transcript could not be imported, as a closed word. Only a file past
/// the read bound is told apart, because it is the one failure the app can
/// state precisely. Every other failure is `Unreadable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadableCause {
    TooLarge,
    Unreadable,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One imported conversational record, in the shape the phone renders.
///
/// The serialized bytes are the protocol, including the two keys that are
/// omitted instead of written as `null` or `false`, so the tests assert the
/// whole body by value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedRecord {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    pub role: Role,
    /// The record's own timestamp, never the time of the import.
    pub at: u64,
    /// The harness's own `message` object, copied unchanged, so a tool call
    /// made at the keyboard reaches the phone as a tool call.
    pub message: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunel_origin: Option<Origin>,
    /// Written only when true. A `false` on the wire would make the phone read
    /// the absent unanswered marker as a decision, not as the ordinary case of
    /// an answered message.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unanswered: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One imported item from a thread the harness returned on resume, in the
/// shape the phone renders.
///
/// It carries an `item` where [`ImportedRecord`] carries a `message`, because
/// a transcript record is a message with a role, while a thread item is typed
/// and may be a command that ran, a file that changed, or an approval request,
/// none of which has a role. Using [`ImportedRecord`] would require inventing a
/// role for a command or dropping every item that is not a message, and
/// dropping them would silently lose most of what a keyboard session does.
///
/// The three keys the two types share have the same meaning in both, so the
/// phone tells live from imported records by one field for either harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedItem {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    /// The *turn's* time, because an item inside a resumed turn has no time of
    /// its own. Every item of one turn shares it, and items within a turn keep
    /// their arrival order.
    pub at: u64,
    /// The harness's own item, copied unchanged.
    pub item: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunel_origin: Option<Origin>,
    /// Written only when true, as in [`ImportedRecord`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub unanswered: bool,
}

/// One imported boundary record: the keyboard-resume marker above the
/// imported records, or the note written in their place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedBoundary {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    #[serde(flatten)]
    pub boundary: Boundary,
    pub at: u64,
}

/// Serializes [`ImportedRecord`], [`ImportedItem`] or [`ImportedBoundary`].
/// Every field is plain JSON data, so serialization cannot fail, and this
/// function holds the one `expect` instead of one per construction site.
fn body<T: Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).expect("an imported record is plain JSON data")
}

/// One conversational record, filtered and parsed enough to place in a
/// trace.
#[derive(Debug, Clone)]
pub(crate) struct HeldRecord {
    /// The transcript's own id for this record, kept so a later import can
    /// resume exactly after it.
    pub uuid: String,
    /// The record's own timestamp in ms since the epoch, never the time of
    /// the import.
    pub at: u64,
    pub role: Role,
    /// Whether a person typed this at the keyboard, classified from the
    /// transcript's origin and prompt-source markers, with a content-shape
    /// fallback for older transcripts. Program prompts and harness notes
    /// must not be shown as the operator's text.
    pub typed: bool,
    /// The harness's own object for this record, copied unchanged, so a tool
    /// call made at the keyboard reaches the phone as a tool call. It is a
    /// transcript record's `message` or a resumed thread's item. The body
    /// function the import publishes through ([`record_body`] or
    /// [`item_body`]) determines which, and this value is never inspected to
    /// decide. The one change is that a transcript record's string content is
    /// normalised into one text block, so the phone renders one shape.
    pub message: serde_json::Value,
}

/// A held period, split into the records shown inline and the records left
/// in older history.
#[derive(Debug, Clone)]
pub(crate) struct HeldPeriod {
    pub records: Vec<HeldRecord>,
    /// Where the inline tail starts. Every record before this index is
    /// appended to the store without being delivered, so the phone's gap
    /// detection draws the marker over those records and fetches them only on
    /// request.
    pub tail_from: usize,
    /// The index of the unanswered message the period ends with, if any.
    pub unanswered: Option<usize>,
    /// Lines that did not parse as JSON. The count is written on the boundary
    /// record, so a partly read transcript is reported as such.
    pub unreadable_lines: usize,
}

/// Why an import produced only the unreadable note: the closed cause and the
/// prose account written beside it.
#[derive(Debug)]
pub(crate) struct Unreadable {
    pub cause: UnreadableCause,
    pub text: String,
}

impl Unreadable {
    /// The transcript is past the size this will read.
    pub(crate) fn too_large(text: String) -> Self {
        Self {
            cause: UnreadableCause::TooLarge,
            text,
        }
    }

    /// Any other failure to find, open or read the transcript.
    pub(crate) fn other(text: String) -> Self {
        Self {
            cause: UnreadableCause::Unreadable,
            text,
        }
    }
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Where a previous import stopped.
///
/// `after_ms` is the later of the last import's end and the time the session
/// went down. Both bounds are needed. Without the first, a second pick-up
/// imports again what the first one imported. Without the second, the first
/// import copies the whole conversation the tunnel already delivered live,
/// which the transcript also contains.
///
/// `skip` holds the transcript ids of every record already imported *at*
/// `after_ms`. The millisecond `after_ms` itself is not excluded. See
/// [`Since::carried`] for why excluding it lost records.
#[derive(Debug, Clone)]
pub(crate) struct Since {
    pub after_ms: u64,
    pub skip: Vec<String>,
}

impl Since {
    /// Whether the record at `at` with id `id` has already been imported.
    ///
    /// **Both importers call this one comparison.** A transcript on disk and a
    /// thread's turns returned over the adapter socket arrive by different
    /// routes and are read by different code, but whether a record was
    /// already imported is one question. Two copies of the test would be two
    /// places to exclude the cursor's millisecond or drop the id check, and
    /// either change silently loses records.
    ///
    /// The cursor's own millisecond is **not excluded**, and the records
    /// already imported from it are listed one id at a time.
    ///
    /// Excluding it (`<=` against a cursor naming a single record) silently
    /// loses records in an ordinary case. Transcript times have millisecond
    /// resolution, two records can share one, and the cursor is written per
    /// record. An import that stops between two records of one millisecond (a
    /// failed store write, a process that died in the loop) leaves the second
    /// record at or below a bound that never moves again. Nothing reports the
    /// loss. Everywhere else this import prefers a visible duplicate to a
    /// silent loss, and this is the same choice.
    ///
    /// The id check is therefore what prevents the cursor's millisecond from
    /// being imported twice. It also covers a case no time comparison can: a
    /// record that appears after the last import with a time the cursor has
    /// already passed.
    pub(crate) fn carried(&self, at: u64, id: &str) -> bool {
        at < self.after_ms || self.skip.iter().any(|carried| carried == id)
    }
}

/// Adds one record that the store accepted to the cursor the next import
/// resumes from.
///
/// **Both importers call this at the same point**: immediately after each
/// record is appended, never after a batch. The cursor reflects what the
/// store accepted, not what was attempted, so after a write fails part way
/// the remaining records are imported next time instead of silently dropped.
///
/// It keeps every id at the cursor's millisecond, not only the last, because
/// two records can share a millisecond. A cursor naming a single record would
/// force [`Since::carried`] to exclude the whole millisecond, and the other
/// record would be lost instead of duplicated.
pub(crate) fn advance_cursor(cursor: &mut Option<ImportCursor>, at: u64, id: &str) {
    match cursor {
        Some(cursor) if cursor.at == at => cursor.uuids.push(id.to_string()),
        _ => {
            *cursor = Some(ImportCursor {
                uuids: vec![id.to_string()],
                at,
            })
        }
    }
}

/// The project directory name under which the harness stores a session's
/// transcript.
///
/// The mapping was measured, not taken from documentation: `/`, `_`, `.` and
/// space each become `-`, and case is preserved. Two different directories
/// can produce one slug, so the slug is a fast path for finding a file and
/// never an identity.
fn project_slug(dir: &Path) -> String {
    dir.to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect()
}

/// The transcript for `session_id`, or why there is none to read.
///
/// The derived path is tried first, and the projects directory is searched
/// only when the file is not there. The search is required, not an
/// optimisation: a transcript has been observed to move from one project
/// directory to another during a session, leaving no copy under the original
/// slug, so derivation alone would find nothing. The search is safe because a
/// session id is a UUID (in a real corpus no id appeared under two project
/// directories), and its cost is bounded by the number of project
/// directories, one per directory the operator has run the harness in.
///
/// `dir` is canonicalized first because the harness resolves symlinks before
/// it builds the slug. Without that, a registry record naming a path through
/// a symlink would derive a directory that does not exist.
pub(crate) fn locate(home: &Path, dir: &Path, session_id: &str) -> Result<PathBuf, Unreadable> {
    let projects = home.join(".claude").join("projects");
    let file = format!("{session_id}.jsonl");
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let derived = projects.join(project_slug(&canonical)).join(&file);
    if derived.is_file() {
        return Ok(derived);
    }
    let entries = std::fs::read_dir(&projects).map_err(|e| {
        Unreadable::other(format!(
            "the harness's transcript directory {} could not be read ({e})",
            projects.display()
        ))
    })?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(&file);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(Unreadable::other(format!(
        "no transcript for session {session_id} was found under {}",
        projects.display()
    )))
}

/// `2026-08-14T13:22:46.236Z` in ms since the epoch, or `None` for anything
/// else.
///
/// The parser is strict about the format and returns `None` on a mismatch
/// without logging. A record whose time cannot be read cannot be placed in a
/// conversation, and a guessed time would put records in the wrong order,
/// which this module must never do. The caller drops such a record. The parser
/// is the one in `claude_native`, so the shim and this import read a harness
/// time the same way.
pub(super) fn parse_iso_ms(raw: &str) -> Option<u64> {
    crate::claude_native::timestamp_ms(raw)
}

/// Whether the harness wrote a record about its own state, as opposed to a
/// conversation turn.
///
/// Three shapes match, and showing any of them would produce a wrong record:
///
/// - a `user` record marked `isMeta`, such as the "Continue from where you
///   left off." that a resume injects. No person typed it.
/// - an assistant record marked `isApiErrorMessage`, or with `message.model`
///   equal to `<synthetic>`. That is the placeholder the *resuming* process
///   writes to close a turn whose answer was never persisted. In the measured
///   corpus the placeholder carries `isApiErrorMessage: false` and is
///   identifiable only by the synthetic model, so both are checked. Showing it
///   would make an unanswered turn look answered, which is the distinction
///   the unanswered-message mark exists to show.
/// - any record on a sidechain, which is a subagent's own conversation.
///   Including one in the main thread would attribute a subagent's text to
///   the model the operator was talking to.
fn is_harness_bookkeeping(rec: &serde_json::Value) -> bool {
    if rec.get("isMeta") == Some(&serde_json::Value::Bool(true)) {
        return true;
    }
    if rec.get("isSidechain") == Some(&serde_json::Value::Bool(true)) {
        return true;
    }
    if rec.get("isApiErrorMessage") == Some(&serde_json::Value::Bool(true)) {
        return true;
    }
    rec.get("message")
        .and_then(|m| m.get("model"))
        .and_then(serde_json::Value::as_str)
        == Some("<synthetic>")
}

/// Converts one transcript line to a record to import, or `None` when the line
/// is not one.
fn held_record(rec: &serde_json::Value) -> Option<HeldRecord> {
    let role = match rec.get("type").and_then(serde_json::Value::as_str)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        // Every conversational record has one of the `type` values matched
        // above and a timestamp. The sidecar types (`file-history-snapshot`,
        // `last-prompt`, `mode`, and others) have neither and are not an
        // error.
        _ => return None,
    };
    if is_harness_bookkeeping(rec) {
        return None;
    }
    let at = parse_iso_ms(rec.get("timestamp").and_then(serde_json::Value::as_str)?)?;
    let uuid = rec
        .get("uuid")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let message = rec.get("message")?;
    let content = message.get("content")?;
    let typed = matches!(role, Role::User) && typed_by_a_person(rec);
    let message = match content.as_str() {
        // Normalised to the block shape the live path carries, so the phone
        // needs one renderer.
        Some(text) => serde_json::json!({
            "role": role.as_wire(),
            "content": [{ "type": "text", "text": text }],
        }),
        None => message.clone(),
    };
    Some(HeldRecord {
        uuid,
        at,
        role,
        typed,
        message,
    })
}

/// Every conversational record after `since`, in time order.
///
/// **The records are sorted. The scan does not stop when the times stop
/// increasing.** Records written by concurrent processes are interleaved out
/// of order in the file (measured), so a scan that stopped at the first
/// decreasing timestamp would silently truncate a held period.
pub(crate) fn read_after(path: &Path, since: &Since) -> Result<HeldPeriod, Unreadable> {
    let meta = std::fs::metadata(path).map_err(|e| {
        Unreadable::other(format!("{} could not be examined ({e})", path.display()))
    })?;
    if meta.len() > MAX_TRANSCRIPT_BYTES {
        return Err(Unreadable::too_large(format!(
            "the transcript at {} is {} bytes, past the {MAX_TRANSCRIPT_BYTES} this will read",
            path.display(),
            meta.len()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| Unreadable::other(format!("{} could not be read ({e})", path.display())))?;
    let mut records = Vec::new();
    let mut unreadable_lines = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            // A partly written final line is normal in a file another process
            // is appending to, so one bad line does not fail the import. It is
            // counted, and the count is shown on the phone.
            unreadable_lines += 1;
            continue;
        };
        let Some(rec) = held_record(&value) else {
            continue;
        };
        // The same comparison filters a thread's resumed turns. See
        // [`Since::carried`] for why the cursor's millisecond is not
        // excluded.
        if since.carried(rec.at, &rec.uuid) {
            continue;
        }
        records.push(rec);
    }
    // The sort is stable, so two records sharing a millisecond keep their file
    // order, which is the only available evidence of which came first.
    records.sort_by_key(|r| r.at);
    let (tail_from, unanswered) = split_tail(&records);
    Ok(HeldPeriod {
        records,
        tail_from,
        unanswered,
        unreadable_lines,
    })
}

/// Where the inline tail begins, and the index of the unanswered message, if
/// any.
///
/// Show the last exchange: text typed at the keyboard and the model's reply, so the
/// inline view pairs a question with its answer. If the session stopped during a reply,
/// the answer was never persisted and the last exchange is incomplete. The tail then
/// contains the last complete exchange followed by the marked unanswered message,
/// preserving the typed text and its context.
fn split_tail(records: &[HeldRecord]) -> (usize, Option<usize>) {
    let starts: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| r.typed)
        .map(|(i, _)| i)
        .collect();
    let Some(&last) = starts.last() else {
        // No record in the period was typed by a person, for example a
        // terminal that only ran work. There is no exchange to show, so the
        // tail is the final record, and the period shows at least one record
        // inline instead of nothing.
        return (records.len().saturating_sub(1), None);
    };
    let answered = records[last..]
        .iter()
        .any(|r| matches!(r.role, Role::Assistant));
    if answered {
        return (last, None);
    }
    // The last typed message is unanswered. The previous exchange, if there
    // is one, gives it context.
    let start = starts
        .len()
        .checked_sub(2)
        .map(|i| starts[i])
        .unwrap_or(last);
    (start, Some(last))
}

/// One item of a held period as the shim forwarded it: the harness's own item,
/// the turn it belongs to, and that turn's time in ms since the epoch.
///
/// The time is the turn's because a resumed turn's items have none. Live items
/// do (the item notifications are per item, with millisecond precision), so
/// only imported items share their turn's time, and in a trace all of one
/// turn's imported items show the same second.
#[derive(Debug, Clone)]
pub(crate) struct HeldItem {
    pub turn_id: String,
    pub item: serde_json::Value,
    pub at: u64,
}

/// The index in a held period where the turns the tunnel already delivered
/// live end.
///
/// Returns the index of the first item of a turn *after* `last_seen`, or
/// `None` when `last_seen` names no turn in the period: either it is absent
/// because no turn was delivered live yet, or it names a turn this thread's
/// history does not contain.
///
/// **The bound is a turn id, not an item id, out of necessity.** The same
/// message has one id in the live stream and another in resumed history, so a
/// bound written from a live item id would match nothing on the next resume
/// and the loss would be silent. A turn id is the only id measured to be the
/// same in both.
///
/// **The named turn is excluded**, with everything before it. A caller that
/// writes this bound asserts that the turn was delivered live from start to
/// end.
///
/// `None` means neither "import nothing" nor "import everything". It means
/// this bound cannot decide, and the caller falls back to the time the session
/// went down. Treating a bound that names a missing turn as "skip nothing"
/// would make the first pick-up of an existing resident import the whole
/// conversation the tunnel already delivered live.
pub(crate) fn after_last_seen_turn(items: &[HeldItem], last_seen: Option<&str>) -> Option<usize> {
    let last_seen = last_seen?;
    let last = items.iter().rposition(|item| item.turn_id == last_seen)?;
    Some(last + 1)
}

/// Converts one item of a resumed thread to a record to import.
///
/// `nth` is the item's position among the items of *its own turn* within this
/// period, used only when the harness gave the item no id. The id built here
/// is what the cursor stores, so the next resume must produce the same string
/// for the same item. An id the harness assigned is stable by construction,
/// and a position is stable as long as the thread's history does not change.
/// Skipping an item without an id would lose it silently, which this import
/// avoids everywhere.
fn item_record(item: &HeldItem, nth: usize) -> HeldRecord {
    let kind = item
        .item
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // A `userMessage` item is text a person typed, which starts an exchange.
    // Every other item kind is the harness's part of the exchange.
    let typed = kind == "userMessage";
    let id = match item.item.get("id").and_then(serde_json::Value::as_str) {
        Some(id) => id.to_string(),
        None => format!("#{nth}"),
    };
    HeldRecord {
        // The id is prefixed with the turn id. The item ids measured on one
        // version of one harness were thread-scoped and sequential, which is a
        // sample, not a guarantee, and a per-turn position alone would collide
        // across turns and silently drop every later turn's first item. A turn
        // id is a UUIDv7 and unique, so the prefix rules out every such
        // collision for a few bytes.
        uuid: format!("{}/{}", item.turn_id, id),
        at: item.at,
        role: if typed { Role::User } else { Role::Assistant },
        typed,
        message: item.item.clone(),
    }
}

/// Builds a held period from the items a resumed thread returned, filtered by
/// the same cursor as a transcript.
///
/// **Arrival order is kept, whereas [`read_after`] sorts.** The two inputs
/// differ. A transcript is a file several processes append to, its records
/// are interleaved out of order, and its timestamps are the only evidence of
/// order. A resumed thread is a sequence the harness returned in order, and
/// its items have no time of their own (each carries its turn's time). Sorting
/// by that time would reorder a turn's items under an unstable sort, and could
/// only move items the harness had already ordered.
///
/// `unreadable_lines` is zero because nothing here was read from a file. An
/// item of a kind this build does not recognise is still imported, and the
/// phone renders what it can, because dropping it would lose the part of a
/// keyboard session that was not conversation.
pub(crate) fn period_from_items(items: &[HeldItem], since: &Since) -> HeldPeriod {
    let mut records = Vec::new();
    let mut nth_in_turn: Vec<(&str, usize)> = Vec::new();
    for item in items {
        let nth = match nth_in_turn.iter_mut().find(|(id, _)| *id == item.turn_id) {
            Some((_, seen)) => {
                *seen += 1;
                *seen
            }
            None => {
                nth_in_turn.push((item.turn_id.as_str(), 0));
                0
            }
        };
        let rec = item_record(item, nth);
        if since.carried(rec.at, &rec.uuid) {
            continue;
        }
        // The same id twice in one period is one record. The shim should never
        // send an item twice, and the cursor cannot filter a repeat, because
        // the cursor is not updated while a period is built. Without this
        // check a period whose items arrived twice would write the same
        // records to the trace twice.
        if records
            .iter()
            .any(|seen: &HeldRecord| seen.uuid == rec.uuid)
        {
            continue;
        }
        records.push(rec);
    }
    let (tail_from, unanswered) = split_tail(&records);
    HeldPeriod {
        records,
        tail_from,
        unanswered,
        unreadable_lines: 0,
    }
}

pub(crate) fn record_body(rec: &HeldRecord, unanswered: bool) -> serde_json::Value {
    body(&ImportedRecord {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        role: rec.role,
        at: rec.at,
        message: rec.message.clone(),
        // The phone's one rule for operator text, as opposed to content the
        // harness wrote itself, also covers imported records.
        tunel_origin: rec.typed.then_some(Origin::Operator),
        unanswered,
    })
}

/// The thread counterpart of [`record_body`]. Once the period is built, the
/// choice between these two functions is the only difference between a
/// transcript import and a thread import.
pub(crate) fn item_body(rec: &HeldRecord, unanswered: bool) -> serde_json::Value {
    body(&ImportedItem {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        at: rec.at,
        item: rec.message.clone(),
        // The same operator marker as in `record_body`.
        tunel_origin: rec.typed.then_some(Origin::Operator),
        unanswered,
    })
}

/// The reconstructed resume boundary: from this point the session continued
/// outside the tunnel.
pub(crate) fn boundary_body(at: u64, unreadable_lines: usize) -> serde_json::Value {
    body(&ImportedBoundary {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        boundary: Boundary::KeyboardResume { unreadable_lines },
        at,
    })
}

/// The note written in place of the imported records. It shows the operator
/// that records are missing, instead of a conversation that resumes as if
/// nothing happened in between.
pub(crate) fn unreadable_body(at: u64, why: &Unreadable) -> serde_json::Value {
    body(&ImportedBoundary {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        boundary: Boundary::Unreadable {
            reason: why.text.clone(),
            cause: Some(why.cause),
        },
        at,
    })
}

// -- A found session's transcript -------------------------------------------
//
// A Claude Code process a resident started with a shell command writes its
// conversation to `~/.claude/projects/<dir>/<uuid>.jsonl`, and the phone shows
// it read-only. Unlike `locate`, this code builds no path. The projects
// directory is opened once and everything below it is opened relative to a
// descriptor, refusing a symlink at each step, because residents can write
// under that directory and another process may replace a path between two
// resolutions. The file is then read only through the one descriptor that was
// checked.

/// How far into a found transcript the search for its first conversational
/// line goes.
///
/// Measured on 2026-10-27 across 409 transcripts on the development machine:
/// the first conversational line ended at most 169,213 bytes in, and at
/// 17,226 bytes or less in 99% of them. Every line before it is the harness's
/// record of its own state. Past this bound the transcript is reported as
/// unreadable, not as having no conversation yet, because lines were written
/// and none of them was conversation.
const FIRST_LINE_SCAN_BYTES: u64 = 4 * 1024 * 1024;

/// The read size used while searching for line boundaries.
const SCAN_CHUNK: u64 = 64 * 1024;

/// Where a page of a found transcript is read from. Every offset is zero or a
/// line start that a previous page reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageCursor {
    /// The newest complete lines.
    Tail,
    /// The newest complete lines ending at this offset.
    Before(u64),
    /// The complete lines starting at this offset.
    After(u64),
}

/// One page of a found transcript.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FoundPage {
    /// Live-shaped records, oldest first.
    pub records: Vec<serde_json::Value>,
    /// The line start this page begins at.
    pub from: u64,
    /// The line start just past this page. A line still being written is never
    /// inside a page, so `end` stops before it.
    pub end: u64,
    /// The transcript's size when the page was read.
    pub size: u64,
    /// Records skipped because each alone exceeds the budget.
    pub too_large: u64,
    /// Lines that would not parse, and conversational lines without the time
    /// or identity needed to place them.
    pub unreadable_lines: u64,
}

fn os_error(what: &str) -> Unreadable {
    Unreadable::other(format!(
        "{what} failed ({})",
        std::io::Error::last_os_error()
    ))
}

fn c_name(name: &str) -> Option<std::ffi::CString> {
    std::ffi::CString::new(name).ok()
}

/// `openat(dir, name, flags | O_CLOEXEC)` as an owned descriptor. `dir` is an
/// open descriptor or `AT_FDCWD`.
fn open_at(
    dir: libc::c_int,
    name: &std::ffi::CStr,
    flags: libc::c_int,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: `name` is NUL-terminated and `dir` is a live descriptor or
    // `AT_FDCWD`; the result is owned by exactly one `OwnedFd`.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by `openat` and nothing else owns it.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// The entry names in the directory `dir`, read through a duplicate of that
/// descriptor instead of by path.
fn entry_names(dir: std::os::fd::BorrowedFd<'_>) -> Result<Vec<std::ffi::CString>, Unreadable> {
    use std::os::fd::AsRawFd;
    // SAFETY: duplicating a live descriptor; the duplicate is handed to
    // `fdopendir`, which owns it from then on and releases it in `closedir`.
    let dup = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(os_error("duplicating the projects directory"));
    }
    // SAFETY: `dup` is a directory descriptor nothing else owns.
    let stream = unsafe { libc::fdopendir(dup) };
    if stream.is_null() {
        let err = os_error("listing the projects directory");
        // SAFETY: `fdopendir` failed, so `dup` is still ours to close.
        unsafe { libc::close(dup) };
        return Err(err);
    }
    let mut names = Vec::new();
    let result = loop {
        // SAFETY: errno is thread-local. Clearing it lets the code tell the
        // end of a listing from a failed read.
        unsafe { *libc::__errno_location() = 0 };
        // SAFETY: `stream` is open until the `closedir` below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let err = std::io::Error::last_os_error();
            break match err.raw_os_error() {
                Some(0) => Ok(()),
                _ => Err(Unreadable::other(format!(
                    "listing the projects directory failed ({err})"
                ))),
            };
        }
        // SAFETY: `d_name` is NUL-terminated and lives until the next
        // `readdir`; it is copied out before then.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    };
    // SAFETY: `stream` came from `fdopendir` and is closed exactly once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

/// The transcript of session `uuid`, opened from `projects` without following
/// a symlink anywhere below it. `Ok(None)` means no transcript has been
/// written yet.
///
/// Each project directory is opened with `O_DIRECTORY|O_NOFOLLOW`, so a
/// symlinked one is not searched. The file is opened with `O_NOFOLLOW` and
/// must be a regular file, and `O_NONBLOCK` prevents a FIFO of that name from
/// blocking the open. The project directory name is never derived from the
/// working directory. The session's file is wherever the search finds it.
pub(crate) fn open_found_transcript(
    projects: &Path,
    uuid: &str,
) -> Result<Option<std::fs::File>, Unreadable> {
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::ffi::OsStrExt;
    // The uuid was validated where it was read. This check only keeps it a
    // single path component, so it cannot leave a project directory whatever
    // a caller passes.
    if uuid.is_empty() || uuid.contains('/') || uuid.starts_with('.') {
        return Err(Unreadable::other(format!("{uuid:?} is not a session id")));
    }
    let leaf = c_name(&format!("{uuid}.jsonl"))
        .ok_or_else(|| Unreadable::other(format!("{uuid:?} is not a session id")))?;
    let root_name = std::ffi::CString::new(projects.as_os_str().as_bytes())
        .map_err(|_| Unreadable::other(format!("{} is not a path", projects.display())))?;
    let root = match open_at(
        libc::AT_FDCWD,
        &root_name,
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        Ok(fd) => fd,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(e) => {
            return Err(Unreadable::other(format!(
                "the harness's transcript directory {} could not be opened ({e})",
                projects.display()
            )))
        }
    };
    for name in entry_names(root.as_fd())? {
        let Ok(project) = open_at(
            root.as_raw_fd(),
            &name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        ) else {
            // A symlink, a plain file, or a directory that cannot be opened
            // is skipped.
            continue;
        };
        let fd = match open_at(
            project.as_raw_fd(),
            &leaf,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY,
        ) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(e) => {
                return Err(Unreadable::other(format!(
                    "the transcript for session {uuid} could not be opened ({e})"
                )))
            }
        };
        let file = std::fs::File::from(fd);
        let meta = file.metadata().map_err(|e| {
            Unreadable::other(format!(
                "the transcript for session {uuid} could not be examined ({e})"
            ))
        })?;
        if !meta.is_file() {
            return Err(Unreadable::other(format!(
                "the transcript for session {uuid} is not a regular file"
            )));
        }
        return Ok(Some(file));
    }
    Ok(None)
}

enum FoundLine {
    Record(serde_json::Value),
    /// A record the harness wrote about its own state, or a sidecar type.
    NotConversation,
    /// A conversational line without the time or id needed to place it.
    Unplaceable,
}

fn classify(line: &serde_json::Value) -> FoundLine {
    match line.get("type").and_then(serde_json::Value::as_str) {
        Some("user" | "assistant") => {}
        _ => return FoundLine::NotConversation,
    }
    if is_harness_bookkeeping(line) {
        return FoundLine::NotConversation;
    }
    match held_record(line) {
        // The transcript's own `timestamp`, copied verbatim. The phone shows a
        // time of day from it, and `held_record` has already rejected a record
        // whose time cannot be read.
        Some(held) => FoundLine::Record(serde_json::json!({
            "type": held.role.as_wire(),
            "message": held.message,
            "timestamp": line.get("timestamp").cloned().unwrap_or_default(),
            "typed": held.typed,
        })),
        None => FoundLine::Unplaceable,
    }
}

/// Whether a found transcript's `user` line is a prompt a person typed, as
/// opposed to something the harness or a driving program put into the
/// conversation: a finished background task's notification, a slash
/// command's echo and output, a compaction summary, an interruption note, a
/// message a program wrote on the harness's stdin.
///
/// The decision uses the harness's own markers, measured on every transcript
/// on the development machine (builds 2.1.226 to 2.1.304). A typed prompt
/// carries `promptSource: "typed"` with `origin.kind: "human"`. A notification
/// carries `origin.kind: "task-notification"` with a `promptSource` of
/// `"system"` or `"sdk"`. A program's message carries `promptSource: "sdk"`
/// with no `origin`. So `origin` decides when present, and `promptSource`
/// otherwise.
///
/// A line with neither marker, from a build that wrote none, is classified by
/// shape: typed when it is a plain string that is not a compaction summary
/// and does not start with a tag (`<command-name>`, `<local-command-stdout>`,
/// `<task-notification>` and similar). In the measured builds, the unmarked
/// lines this rule classifies as typed are `/compact` echoes. Every other
/// unmarked line was a tag, a summary or a block array.
fn typed_by_a_person(line: &serde_json::Value) -> bool {
    if let Some(origin) = line.get("origin") {
        return origin.get("kind").and_then(serde_json::Value::as_str) == Some("human");
    }
    if let Some(source) = line.get("promptSource") {
        return source.as_str() == Some("typed");
    }
    if line.get("isCompactSummary") == Some(&serde_json::Value::Bool(true)) {
        return false;
    }
    line.get("message")
        .and_then(|m| m.get("content"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|text| !text.trim_start().starts_with('<'))
}

/// One transcript line as a live-shaped record:
/// `{"type": "user"|"assistant", "message": {…}, "timestamp": "<ISO 8601>",
/// "typed": bool}`, with the timestamp as the transcript wrote it and no
/// `tunel_origin`, because text typed into a found session is not the
/// operator's own message. `typed` is [`typed_by_a_person`], and false on
/// every assistant line. Returns `None` for harness state records, sidecar
/// lines and lines that cannot be placed. The page reader classifies lines
/// itself, and this function exposes that classification to the tests.
#[cfg(test)]
pub(crate) fn found_record(line: &serde_json::Value) -> Option<serde_json::Value> {
    match classify(line) {
        FoundLine::Record(rec) => Some(rec),
        FoundLine::NotConversation | FoundLine::Unplaceable => None,
    }
}

fn read_range(file: &std::fs::File, from: u64, to: u64) -> Result<Vec<u8>, Unreadable> {
    use std::os::unix::fs::FileExt;
    let mut buf = vec![0u8; (to - from) as usize];
    file.read_exact_at(&mut buf, from)
        .map_err(|e| Unreadable::other(format!("the transcript could not be read ({e})")))?;
    Ok(buf)
}

/// The offset just past the last newline before `size`, where the complete
/// lines end.
fn complete_end(file: &std::fs::File, size: u64) -> Result<u64, Unreadable> {
    let mut pos = size;
    while pos > 0 {
        let from = pos.saturating_sub(SCAN_CHUNK);
        let chunk = read_range(file, from, pos)?;
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            return Ok(from + i as u64 + 1);
        }
        pos = from;
    }
    Ok(0)
}

/// The complete line starting at `start`, without its newline, and the offset
/// just past it. Returns `None` when no newline comes before `limit`.
fn line_from(
    file: &std::fs::File,
    start: u64,
    limit: u64,
) -> Result<Option<(Vec<u8>, u64)>, Unreadable> {
    let mut line = Vec::new();
    let mut pos = start;
    while pos < limit {
        let to = (pos + SCAN_CHUNK).min(limit);
        let chunk = read_range(file, pos, to)?;
        if let Some(i) = chunk.iter().position(|&b| b == b'\n') {
            line.extend_from_slice(&chunk[..i]);
            return Ok(Some((line, pos + i as u64 + 1)));
        }
        line.extend_from_slice(&chunk);
        pos = to;
    }
    Ok(None)
}

/// The complete line ending just before `end` (whose last byte is a newline),
/// without that newline, and the offset it starts at.
fn line_before(file: &std::fs::File, end: u64) -> Result<(Vec<u8>, u64), Unreadable> {
    let newline = end - 1;
    let mut pos = newline;
    let start = loop {
        if pos == 0 {
            break 0;
        }
        let from = pos.saturating_sub(SCAN_CHUNK);
        let chunk = read_range(file, from, pos)?;
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            break from + i as u64 + 1;
        }
        pos = from;
    };
    Ok((read_range(file, start, newline)?, start))
}

/// The `cwd` the transcript's first conversational line carries, or
/// `Ok(None)` when no complete conversational line has been written yet.
fn first_cwd(file: &std::fs::File, complete: u64) -> Result<Option<Option<String>>, Unreadable> {
    let limit = complete.min(FIRST_LINE_SCAN_BYTES);
    let mut pos = 0;
    while let Some((bytes, next)) = line_from(file, pos, limit)? {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            if matches!(
                value.get("type").and_then(serde_json::Value::as_str),
                Some("user" | "assistant")
            ) {
                return Ok(Some(
                    value
                        .get("cwd")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                ));
            }
        }
        pos = next;
    }
    if limit < complete {
        return Err(Unreadable::other(format!(
            "no conversation in the first {FIRST_LINE_SCAN_BYTES} bytes of the transcript"
        )));
    }
    Ok(None)
}

fn is_line_start(file: &std::fs::File, at: u64, size: u64) -> Result<bool, Unreadable> {
    if at == 0 {
        return Ok(true);
    }
    if at > size {
        return Ok(false);
    }
    Ok(read_range(file, at - 1, at)?[0] == b'\n')
}

struct Filling {
    records: Vec<serde_json::Value>,
    spent: usize,
    budget: usize,
    too_large: u64,
    unreadable_lines: u64,
}

impl Filling {
    /// Adds one line to the page. Returns `false` when the line's record does
    /// not fit beside the records already on the page, and the line is not
    /// consumed.
    fn take(&mut self, bytes: &[u8]) -> bool {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            self.unreadable_lines += 1;
            return true;
        };
        match classify(&value) {
            FoundLine::NotConversation => true,
            FoundLine::Unplaceable => {
                self.unreadable_lines += 1;
                true
            }
            FoundLine::Record(rec) => {
                // Images are removed before the size is measured. A
                // screenshot's base64 alone exceeds any page budget, and the
                // record would otherwise be skipped as too large instead of
                // shown with its placeholder line. The cursors are line starts
                // in the raw file, so a smaller record does not move any page
                // boundary a later page depends on.
                let rec = crate::trace_images::without_images(rec);
                let cost = serde_json::to_string(&rec).map_or(usize::MAX, |s| s.len() + 1);
                if cost > self.budget {
                    // The record is skipped. Otherwise no page could ever
                    // move past it.
                    self.too_large += 1;
                    true
                } else if self.spent + cost > self.budget {
                    false
                } else {
                    self.spent += cost;
                    self.records.push(rec);
                    true
                }
            }
        }
    }
}

/// One page of a found transcript, read from `file` alone.
///
/// The size is read from `fstat` once, at entry, and nothing past it (or past
/// [`MAX_TRANSCRIPT_BYTES`]) is read. Only complete lines are served: a
/// trailing line with no newline is still being written, and `end` stops
/// before it. Every image in a record is replaced by its one-line placeholder
/// ([`crate::trace_images::without_images`]). Each record is counted against
/// `budget` as served, by its serialized length plus one for the separator. A
/// record that alone exceeds `budget` is counted in `too_large` and skipped, so
/// a cursor always advances.
///
/// The transcript is served only if its **first** conversational line's `cwd`
/// is `expect_cwd`. Later lines are not compared: in measured transcripts,
/// their `cwd` follows the harness's shell into subdirectories while the
/// process's own directory stays where it started. `Ok(None)` means no
/// conversational line has been written yet.
pub(crate) fn found_page(
    file: &std::fs::File,
    cursor: PageCursor,
    budget: usize,
    expect_cwd: &Path,
) -> Result<Option<FoundPage>, Unreadable> {
    let size = file
        .metadata()
        .map_err(|e| Unreadable::other(format!("the transcript could not be examined ({e})")))?
        .len();
    if size > MAX_TRANSCRIPT_BYTES {
        return Err(Unreadable::other(format!(
            "the transcript is {size} bytes, past the {MAX_TRANSCRIPT_BYTES} this will read"
        )));
    }
    let complete = complete_end(file, size)?;
    match first_cwd(file, complete)? {
        None => return Ok(None),
        Some(Some(cwd)) if Path::new(&cwd) == expect_cwd => {}
        Some(_) => {
            return Err(Unreadable::other(
                "the transcript was started in another directory".to_string(),
            ))
        }
    }
    let mut fill = Filling {
        records: Vec::new(),
        spent: 0,
        budget,
        too_large: 0,
        unreadable_lines: 0,
    };
    let (from, end) = match cursor {
        PageCursor::Tail | PageCursor::Before(_) => {
            let end = match cursor {
                PageCursor::Before(at) => {
                    if !is_line_start(file, at, complete)? {
                        return Err(Unreadable::other(format!(
                            "{at} is not the start of a line in the transcript"
                        )));
                    }
                    at
                }
                _ => complete,
            };
            let mut from = end;
            while from > 0 {
                let (bytes, start) = line_before(file, from)?;
                if !fill.take(&bytes) {
                    break;
                }
                from = start;
            }
            fill.records.reverse();
            (from, end)
        }
        PageCursor::After(at) => {
            if !is_line_start(file, at, complete)? {
                return Err(Unreadable::other(format!(
                    "{at} is not the start of a line in the transcript"
                )));
            }
            let mut end = at;
            while let Some((bytes, next)) = line_from(file, end, complete)? {
                if !fill.take(&bytes) {
                    break;
                }
                end = next;
            }
            (at, end)
        }
    };
    Ok(Some(FoundPage {
        records: fill.records,
        from,
        end,
        size,
        too_large: fill.too_large,
        unreadable_lines: fill.unreadable_lines,
    }))
}

#[cfg(test)]
mod tests;

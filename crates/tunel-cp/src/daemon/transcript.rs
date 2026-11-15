//! What was said at a keyboard while the tunnel was not watching.
//!
//! A session held outside the tunnel — stopped from the phone, carried on with
//! `claude --resume` in a terminal, picked back up — leaves no trace here at
//! all. The tunnel cannot witness a keyboard, so the only account of that
//! period is the harness's own transcript, and this module reads it.
//!
//! Three properties shape everything below.
//!
//! **The file belongs to another program.** Its format is outside this
//! project's control and can change without warning. So every step degrades to
//! "we could not read it" and never to a wrong record: a line that will not
//! parse is skipped and counted, a record whose time cannot be read is
//! ignored, and a transcript that cannot be found or opened produces one
//! honest note rather than a reconstruction.
//!
//! **What comes out is marked as imported.** Every record this module produces
//! carries `"type": "imported"` on the wire — its own kind, not the kind a
//! witnessed record carries with a label added to the text. An agent reading a
//! trace tells the two apart by reading a field.
//!
//! **The path is derived, never supplied.** It is built from the registry's own
//! `session_id` and the resident's own directory, and deliberately does not
//! travel through `browse.rs`. That module's contract is device-supplied paths;
//! widening it to also mean "paths we derived ourselves" is how a containment
//! check acquires a second meaning and then a bypass.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::registry::ImportCursor;

/// How much transcript this will read before giving up on it.
///
/// A bound rather than a limit anyone is expected to reach: the largest
/// transcript observed while this was written was under a hundred kilobytes,
/// and a session would have to run for a very long time to approach this. It
/// exists because the read happens while the resident's lifecycle gate is held,
/// and an unbounded read there is the shape of defect this round spent a task
/// removing from the stop path. Over the bound the import degrades to its note,
/// which is the same answer as any other unreadable file.
pub(crate) const MAX_TRANSCRIPT_BYTES: u64 = 32 * 1024 * 1024;

/// The wire `type` every record produced here carries. Its own kind, so
/// witnessed and imported are told apart by reading one field.
///
/// A type with one variant rather than a `&str`, because that field is the
/// whole of the distinction: a record built through these types cannot come
/// out claiming to be a witnessed one, however the fields around it are
/// filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Imported,
}

/// Where the words came from. One value today; a field rather than an
/// assumption because "imported" says only that the tunnel did not see it
/// happen, and the next thing that is true of will not be a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Terminal,
}

/// Whose words these are, where the phone needs telling.
///
/// The same marker `deliver_chat` puts on the operator's own typed text, so
/// the phone has one rule for "this is what the operator said" rather than one
/// per path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Operator,
}

/// Who said it. The transcript's `user` records are two different things —
/// what a person typed, and what the harness fed back into its own
/// conversation — and [`HeldRecord::typed`] is what separates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    /// The word on the wire, its own method for the reason the lifecycle
    /// marks' subtypes are: it is written into a durable trace and read back
    /// later, so it must not move when a variant is renamed here. Tied to the
    /// derive above by a test, since both produce it.
    fn as_wire(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// The two boundaries an import can put in a trace, and what each is allowed
/// to carry.
///
/// Internally tagged on `subtype`, which makes the degradation structural
/// rather than a convention: `reason` — the note that stands where the words
/// would have been — is expressible on [`Boundary::Unreadable`] and nowhere
/// else, and `unreadable_lines` — how much of a transcript that *was* read
/// would not parse — only on [`Boundary::KeyboardResume`]. A boundary claiming
/// both would be claiming the transcript was and was not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum Boundary {
    /// The reconstructed boundary: the session was carried on at a keyboard
    /// from about here. Inferred from the transcript's own timestamps —
    /// nothing witnessed it — which is why it is an imported record and not a
    /// lifecycle mark.
    KeyboardResume {
        /// Lines that would not parse. Omitted when there were none: a
        /// transcript read whole must not claim lines it could not read, and a
        /// zero written out reads as a claim rather than as silence.
        #[serde(default, skip_serializing_if = "is_zero")]
        unreadable_lines: usize,
    },
    /// The honest failure. The transcript could not be found, opened, or read,
    /// and this record says so where the words would have been.
    Unreadable { reason: String },
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One imported conversational record, in the shape the phone renders.
///
/// Every field is here because a site writes it today, and this serializes to
/// exactly those bytes — including the two keys that are omitted rather than
/// written as `null` or `false`. Porting the construction below onto this type
/// must not rewrite the protocol, so the tests assert the whole body by value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedRecord {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    pub role: Role,
    /// When it was said, from the record's own timestamp. Never the time of
    /// the import.
    pub at: u64,
    /// The harness's own `message` object, carried through rather than
    /// rewritten, so a tool call held at the keyboard reaches the phone as a
    /// tool call.
    pub message: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunel_origin: Option<Origin>,
    /// Written only when true. A `false` on the wire would have the phone draw
    /// the dangling-message marker's absence as a decision rather than as the
    /// ordinary case.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unanswered: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One imported item out of a thread a harness handed back, in the shape the
/// phone renders.
///
/// The sibling of [`ImportedRecord`], and it carries an `item` where that
/// carries a `message` because the two are different things: a transcript's
/// record *is* a message with a role, and a thread's item is a typed thing that
/// may be a command that ran, a file that changed, or an approval that was
/// asked — none of which has a role, and none of which is expressible as one.
/// Forcing them into the record above would mean either inventing a role for a
/// command or dropping every item that is not a message, and the second is a
/// silent loss of most of what a keyboard session does.
///
/// The three keys they share mean exactly the same thing in both, which is what
/// lets the phone tell witnessed from imported by reading one field whichever
/// harness produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedItem {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    /// When it was said. The *turn's* time, because an item inside a resumed
    /// turn carries none of its own — so every item of one turn shares it, and
    /// the order within a turn is the order they arrived in.
    pub at: u64,
    /// The harness's own item, carried through rather than rewritten, so
    /// whatever it was at the keyboard is what reaches the phone.
    pub item: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunel_origin: Option<Origin>,
    /// Written only when true, for the reason its neighbour in
    /// [`ImportedRecord`] is.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unanswered: bool,
}

/// One imported boundary record: the sentence that explains everything under
/// it, or the note that stands where the words would have been.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedBoundary {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    pub source: Source,
    #[serde(flatten)]
    pub boundary: Boundary,
    pub at: u64,
}

/// The body bytes for one of the types above. Infallible in practice — every
/// field is plain JSON data — and one place saying so rather than an `expect`
/// at each construction site.
fn body<T: Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).expect("an imported record is plain JSON data")
}

/// One conversational record, already filtered and already understood well
/// enough to place in a trace.
#[derive(Debug, Clone)]
pub(crate) struct HeldRecord {
    /// The transcript's own identity for this record, kept so a later import
    /// can resume from exactly where this one stopped.
    pub uuid: String,
    /// When it was said, in ms since the epoch, from the record's own
    /// timestamp. Never the time of the import.
    pub at: u64,
    pub role: Role,
    /// Whether a person typed this at the keyboard. True only for a `user`
    /// record whose content is a plain string, which is the shape the harness
    /// writes for a typed prompt — a `user` record carrying a content *array*
    /// is the harness feeding a tool result or an injected note back into its
    /// own conversation, and showing that as the operator's words would be a
    /// wrong record.
    pub typed: bool,
    /// The harness's own object for this record, carried through rather than
    /// rewritten, so a tool call held at the keyboard reaches the phone as a
    /// tool call. A transcript record's `message`, or a resumed thread's item —
    /// which of the two is decided by the body function the import is publishing
    /// through, [`record_body`] or [`item_body`], and never by inspecting this.
    /// The single exception is a transcript record's string content, normalised
    /// into one text block so the phone has one shape to render.
    pub message: serde_json::Value,
}

/// A held period, split into what the phone is shown inline and what sits
/// behind the gap marker.
#[derive(Debug, Clone)]
pub(crate) struct HeldPeriod {
    pub records: Vec<HeldRecord>,
    /// Where the inline tail starts. Everything before this index is appended
    /// to the store without being delivered, so the phone's own gap detection
    /// draws the marker over it and fetches it only if asked.
    pub tail_from: usize,
    /// The index of a message nobody answered, if the period ends in one.
    pub unanswered: Option<usize>,
    /// Lines that would not parse as JSON. Reported on the boundary record
    /// rather than swallowed: a transcript this control plane could only
    /// partly read must say so.
    pub unreadable_lines: usize,
}

/// Why an import produced nothing but a note.
#[derive(Debug)]
pub(crate) struct Unreadable(pub String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a previous import stopped.
///
/// `after_ms` is the later of the last import's own end and the moment the
/// session went down. Both bounds are needed: without the first a second
/// pick-up re-imports what the first one carried, and without the second the
/// very first import carries the whole witnessed conversation — which is in
/// this file too, written by a resident whose words the tunnel already had.
///
/// `skip` holds the transcript's own identities for every record already
/// carried across *at* `after_ms`. The millisecond itself is open — see
/// [`read_after`] for why closing it lost records.
#[derive(Debug, Clone)]
pub(crate) struct Since {
    pub after_ms: u64,
    pub skip: Vec<String>,
}

impl Since {
    /// Whether the record at `at` identified by `id` has already been carried
    /// across.
    ///
    /// **One comparison, called by both importers**, rather than the same two
    /// lines written twice. A transcript on disk and a thread's turns handed
    /// back over the adapter socket arrive by different routes and are read by
    /// different code, but "has this already been imported" is one question
    /// with one answer, and two copies of it would be two chances to close the
    /// millisecond below or drop the name check — either of which is a silent
    /// loss.
    ///
    /// The cursor's own millisecond stays **open**, and what has already been
    /// carried out of it is named one id at a time.
    ///
    /// Closing it — `<=` against a cursor naming a single record — is a silent
    /// loss, and the shape that produces one is ordinary: transcript times have
    /// millisecond resolution, two records can share one, and the cursor is
    /// written per record, so an import that stops between two siblings (a
    /// store write that failed, a process that died mid-loop) leaves the second
    /// one below a bound that never moves again. Nothing reports it; the words
    /// are simply not in the account. The trade everywhere else in this import
    /// is a visible duplicate over a silent loss, and this is the same trade.
    ///
    /// Which also makes the name check the mechanism rather than a guard: it is
    /// what keeps the open millisecond from re-importing what came out of it,
    /// and it covers the case no comparison of times can — a record that
    /// appears after the last import bearing a time it has already passed.
    pub(crate) fn carried(&self, at: u64, id: &str) -> bool {
        at < self.after_ms || self.skip.iter().any(|carried| carried == id)
    }
}

/// Folds one record that reached the store into the cursor the next import
/// resumes from.
///
/// **Called by both importers, from the same place in each**: immediately after
/// a record lands, never after a batch. The cursor is written from what the
/// store actually took and never from what was intended, so a write that fails
/// part way leaves the rest owed rather than silently dropped.
///
/// It accumulates every id at its own millisecond rather than only the last,
/// because two records can share one: a cursor naming a single record forces
/// its whole millisecond to be excluded by [`Since::carried`], and the sibling
/// beside it is then lost rather than duplicated.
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

/// The project directory name the harness files a session's transcript under.
///
/// Measured rather than derived from documentation: `/`, `_`, `.` and space
/// each become `-`, and case is preserved. The mapping is lossy — two
/// different directories can produce one slug — so this is a fast path for
/// finding a file and never an identity.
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
/// The derived path is tried first and the projects directory is searched only
/// if it is not there. That order is not an optimisation: a transcript has been
/// observed to relocate from one project directory to another mid-session, with
/// no copy left behind under the original slug, so a pure derivation would have
/// found nothing at all. The search is safe because a session id is a UUID —
/// across a real corpus no id appeared under two project directories — and
/// bounded by the number of project directories, which is one per directory the
/// operator has ever run the harness in.
///
/// `dir` is canonicalized first because the harness resolves symlinks before it
/// builds the slug, so a registry record naming a path through a symlink would
/// otherwise derive a directory that does not exist.
pub(crate) fn locate(home: &Path, dir: &Path, session_id: &str) -> Result<PathBuf, Unreadable> {
    let projects = home.join(".claude").join("projects");
    let file = format!("{session_id}.jsonl");
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let derived = projects.join(project_slug(&canonical)).join(&file);
    if derived.is_file() {
        return Ok(derived);
    }
    let entries = std::fs::read_dir(&projects).map_err(|e| {
        Unreadable(format!(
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
    Err(Unreadable(format!(
        "no transcript for session {session_id} was found under {}",
        projects.display()
    )))
}

/// `2026-08-14T13:22:46.236Z` in ms since the epoch, or `None` for anything
/// else.
///
/// Deliberately strict about the shape and silent about a mismatch: a record
/// whose time cannot be read cannot be placed in a conversation, and guessing
/// one would put words in the wrong order — which is a wrong record, the thing
/// this module must never produce. The caller drops such a record. The one
/// parser lives beside the Claude identity rules, so the shim and this import
/// read a harness time the same way.
pub(super) fn parse_iso_ms(raw: &str) -> Option<u64> {
    crate::claude_native::timestamp_ms(raw)
}

/// Whether a record was written by the harness about itself rather than said by
/// anybody.
///
/// Three shapes, each of which would be a wrong record if it were shown:
///
/// - a `user` record marked `isMeta`, which is the "Continue from where you
///   left off." a resume injects. Nobody typed it.
/// - an assistant record marked `isApiErrorMessage`, and the same record's
///   other tell, `message.model` reading `<synthetic>` — the placeholder the
///   *resuming* process writes to close a turn whose answer was never
///   persisted. Measured: in the corpus this was written against, that
///   placeholder carries `isApiErrorMessage: false` and is identifiable only by
///   the synthetic model, so both are checked. Showing it would make a turn
///   nobody answered look answered, which is exactly the distinction the
///   dangling-message mark exists to preserve.
/// - anything on a sidechain, which is a subagent's own conversation. Folding
///   one into the main thread would attribute a subagent's words to the model
///   the operator was talking to.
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

/// One transcript line as a record worth carrying, or nothing.
fn held_record(rec: &serde_json::Value) -> Option<HeldRecord> {
    let role = match rec.get("type").and_then(serde_json::Value::as_str)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        // Every conversational record carries a type this recognises and a
        // timestamp; the sidecar types (`file-history-snapshot`, `last-prompt`,
        // `mode`, and the rest) carry neither and are not an error.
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
    // A typed prompt is written as a plain string; anything the harness put
    // into its own conversation is written as a block array.
    let typed = matches!(role, Role::User) && content.is_string();
    let message = match content.as_str() {
        // Normalised to the block shape the live path already carries, so the
        // phone has one renderer rather than two.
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

/// Everything said after `since`, in the order it was said.
///
/// **Sorted, never scanned until the times stop increasing.** Records written
/// by concurrent processes interleave out of order in the file — measured, not
/// assumed — so a walk that stopped at the first decreasing timestamp would
/// silently truncate a held period.
pub(crate) fn read_after(path: &Path, since: &Since) -> Result<HeldPeriod, Unreadable> {
    let meta = std::fs::metadata(path)
        .map_err(|e| Unreadable(format!("{} could not be examined ({e})", path.display())))?;
    if meta.len() > MAX_TRANSCRIPT_BYTES {
        return Err(Unreadable(format!(
            "the transcript at {} is {} bytes, past the {MAX_TRANSCRIPT_BYTES} this will read",
            path.display(),
            meta.len()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| Unreadable(format!("{} could not be read ({e})", path.display())))?;
    let mut records = Vec::new();
    let mut unreadable_lines = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            // A partly-written final line is ordinary in a file another process
            // is appending to, so one bad line is not a failed import — but it
            // is counted, and the count reaches the phone.
            unreadable_lines += 1;
            continue;
        };
        let Some(rec) = held_record(&value) else {
            continue;
        };
        // The open millisecond and the names carried out of it, in the one
        // comparison a thread's resumed turns are filtered by too. See
        // [`Since::carried`] for why the millisecond stays open.
        if since.carried(rec.at, &rec.uuid) {
            continue;
        }
        records.push(rec);
    }
    // Stable, so two records sharing a millisecond keep the order the file put
    // them in — which is the only evidence available about which came first.
    records.sort_by_key(|r| r.at);
    let (tail_from, unanswered) = split_tail(&records);
    Ok(HeldPeriod {
        records,
        tail_from,
        unanswered,
        unreadable_lines,
    })
}

/// Where the inline tail begins, and which message — if any — nobody answered.
///
/// The operator's decision is the *last exchange*, not the last message: what
/// they typed at the keyboard and the model's reply, so they come back to a
/// conversation rather than to an answer with no visible question. And when the
/// session was stopped mid-reply the answer was never persisted at all, so the
/// last exchange sometimes does not exist — in which case the tail is the last
/// *complete* exchange with the unanswered message below it, marked. Neither
/// hiding what the operator said, nor returning them to a question with no
/// context.
fn split_tail(records: &[HeldRecord]) -> (usize, Option<usize>) {
    let starts: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| r.typed)
        .map(|(i, _)| i)
        .collect();
    let Some(&last) = starts.last() else {
        // Nothing a person typed in the whole period — a terminal that only
        // ran work, say. There is no exchange to show, so the tail is the final
        // record: something inline beats a gap marker with nothing under it.
        return (records.len().saturating_sub(1), None);
    };
    let answered = records[last..]
        .iter()
        .any(|r| matches!(r.role, Role::Assistant));
    if answered {
        return (last, None);
    }
    // Dangling. The previous exchange, if there is one, is what gives the
    // unanswered message its context.
    let start = starts
        .len()
        .checked_sub(2)
        .map(|i| starts[i])
        .unwrap_or(last);
    (start, Some(last))
}

/// One item of a period a keyboard held, as the shim forwarded it: the
/// harness's own item, the turn it belongs to, and that turn's own time in ms
/// since the epoch.
///
/// The turn's time and not the item's because a resumed turn's items carry
/// none. Live ones do — the item notifications are per-item and millisecond
/// precise — so this coarseness is a property of the import path specifically,
/// and stating it is cheaper than a reader discovering it from a trace where a
/// turn's items all share a second.
#[derive(Debug, Clone)]
pub(crate) struct HeldItem {
    pub turn_id: String,
    pub item: serde_json::Value,
    pub at: u64,
}

/// Where in a held period the turns the tunnel already watched stop.
///
/// Answers the index of the first item belonging to a turn *after* `last_seen`,
/// or `None` when `last_seen` names no turn in the period at all — absent
/// because nothing has been watched yet, or naming a turn this thread's history
/// does not carry.
///
/// **Keyed on a turn and not on an item, and that is not a preference.** The
/// same message arrives under one id in the live stream and another in resumed
/// history, so a bound written from a live item id would match nothing on the
/// next resume and the loss would be silent. A turn id is the one identity
/// measured to survive that boundary.
///
/// **The turn it names is itself excluded**, along with everything before it:
/// it was watched from beginning to end, which is what a caller writing this
/// bound is asserting.
///
/// `None` is deliberately not "carry nothing" and deliberately not "carry
/// everything" — it is "this bound cannot answer", and the caller falls back to
/// the time the session went down. A bound that named a turn nobody can find
/// and was read as "skip nothing" on its own would flood the first pick-up of
/// an existing resident with the whole conversation the tunnel delivered live.
pub(crate) fn after_last_seen_turn(items: &[HeldItem], last_seen: Option<&str>) -> Option<usize> {
    let last_seen = last_seen?;
    let last = items.iter().rposition(|item| item.turn_id == last_seen)?;
    Some(last + 1)
}

/// One item of a resumed thread as a record worth carrying, or nothing.
///
/// `nth` is the item's position among the items of *its own turn* within this
/// period, and is used only when the harness gave the item no id of its own.
/// The identity it builds is what the cursor holds, so it must be the same
/// string the next resume produces for the same item: an id the harness minted
/// is that by construction, and a position is that as long as the thread's
/// history does not change under it. Skipping an id-less item instead would be
/// a silent loss, which this import trades away everywhere else.
fn item_record(item: &HeldItem, nth: usize) -> HeldRecord {
    let kind = item
        .item
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // What a person typed at the keyboard, which is what an exchange starts
    // with. Every other item kind is the harness's side of one.
    let typed = kind == "userMessage";
    let id = match item.item.get("id").and_then(serde_json::Value::as_str) {
        Some(id) => id.to_string(),
        None => format!("#{nth}"),
    };
    HeldRecord {
        // Compound, because the item ids measured on one version of one harness
        // were thread-scoped and sequential — which is a sample, not a
        // guarantee, and a per-turn ordinal would collide across turns and
        // silently swallow every later turn's first item. A turn id is a UUIDv7
        // and unique by construction, so prefixing costs a few bytes and
        // removes the whole class.
        uuid: format!("{}/{}", item.turn_id, id),
        at: item.at,
        role: if typed { Role::User } else { Role::Assistant },
        typed,
        message: item.item.clone(),
    }
}

/// A held period out of the items a resumed thread gave back, filtered by the
/// same cursor a transcript is filtered by.
///
/// **Arrival order is kept, where [`read_after`] sorts.** That difference is
/// deliberate and the two situations are opposite. A transcript is a file
/// several processes append to, whose records interleave out of order, and its
/// timestamps are the only evidence of what came first. A resumed thread is a
/// sequence the harness handed back in order, whose items carry no time at all
/// — every item of a turn wears the turn's — so sorting by that time would
/// shuffle a turn's items on any sort that is not stable, and could only ever
/// reorder what the harness had already put in order.
///
/// `unreadable_lines` is zero and means it: nothing here was read from a file,
/// so there are no lines that would not parse. An item this build does not
/// understand is still carried — the phone draws what it can of it — because
/// the alternative is dropping the part of a keyboard session that was not
/// conversation.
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
        // The same identity twice in one period is one record. Nothing should
        // send it twice, and the cursor cannot catch it when it does — a cursor
        // is written after a period, not during one — so a period whose items
        // arrived twice would put the same words in the trace twice and then
        // record both as carried.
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

/// One imported record, in the shape the phone renders.
pub(crate) fn record_body(rec: &HeldRecord, unanswered: bool) -> serde_json::Value {
    body(&ImportedRecord {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        role: rec.role,
        at: rec.at,
        message: rec.message.clone(),
        // The same marker `deliver_chat` puts on the operator's own words, so
        // the phone's one rule for "this is what the operator said, not
        // something the harness fed itself" covers imported records too.
        tunel_origin: rec.typed.then_some(Origin::Operator),
        unanswered,
    })
}

/// One imported item, in the shape the phone renders. The sibling of
/// [`record_body`], and the only thing that differs between a transcript
/// import and a thread import once the period has been built.
pub(crate) fn item_body(rec: &HeldRecord, unanswered: bool) -> serde_json::Value {
    body(&ImportedItem {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        at: rec.at,
        item: rec.message.clone(),
        // The same marker `deliver_chat` puts on the operator's own words, so
        // the phone's one rule for "this is what the operator said" covers an
        // imported item too.
        tunel_origin: rec.typed.then_some(Origin::Operator),
        unanswered,
    })
}

/// The reconstructed resume boundary: from here the session was carried on
/// somewhere this tunnel could not see.
pub(crate) fn boundary_body(at: u64, unreadable_lines: usize) -> serde_json::Value {
    body(&ImportedBoundary {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        boundary: Boundary::KeyboardResume { unreadable_lines },
        at,
    })
}

/// The note that stands where the words would have been. A hole the operator
/// can see beats a conversation that silently resumes as though nothing
/// happened in between.
pub(crate) fn unreadable_body(at: u64, why: &str) -> serde_json::Value {
    body(&ImportedBoundary {
        kind: RecordKind::Imported,
        source: Source::Terminal,
        boundary: Boundary::Unreadable {
            reason: why.to_string(),
        },
        at,
    })
}

// -- A found session's transcript -------------------------------------------
//
// A Claude Code process a resident started with a shell command writes its
// conversation to `~/.claude/projects/<dir>/<uuid>.jsonl`, and the phone shows
// it read-only. Unlike `locate`, nothing here builds a path: the projects
// directory is opened once and everything below it is opened relative to a
// descriptor, refusing a symlink at each step, because residents can write
// under that directory and a path re-resolved later is a path someone else may
// have moved. The file is then read only through the one descriptor that was
// checked.

/// How far into a found transcript its first conversational line is looked
/// for.
///
/// Measured on 2026-10-27 across 409 transcripts on this machine: the first
/// conversational line ended at most 169,213 bytes in, and at 17,226 bytes or
/// less in 99% of them. Every line before it is the harness's own
/// bookkeeping. Past this bound the transcript is unreadable, not "not yet",
/// because lines were written and none of them was conversation.
const FIRST_LINE_SCAN_BYTES: u64 = 4 * 1024 * 1024;

/// How much is read at a time while looking for a line's edges.
const SCAN_CHUNK: u64 = 64 * 1024;

/// Where a page of a found transcript is read from. Every offset is a line
/// start a previous page reported, or zero.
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
    /// The line start just past this page. A line still being written is
    /// never inside a page, so this stops before it.
    pub end: u64,
    /// The transcript's size when the page was read.
    pub size: u64,
    /// Records stepped over because one alone exceeds the budget.
    pub too_large: u64,
    /// Lines that would not parse, and conversational lines without the time
    /// or identity needed to place them.
    pub unreadable_lines: u64,
}

fn os_error(what: &str) -> Unreadable {
    Unreadable(format!(
        "{what} failed ({})",
        std::io::Error::last_os_error()
    ))
}

fn c_name(name: &str) -> Option<std::ffi::CString> {
    std::ffi::CString::new(name).ok()
}

/// `openat(dir, name, flags)`, as an owned descriptor. `dir` is a live
/// descriptor or `AT_FDCWD`.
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

/// The names in the directory `dir`, read through a duplicate of that
/// descriptor rather than by path.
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
        // SAFETY: errno is thread-local; clearing it is how the end of a
        // listing is told from a failed read.
        unsafe { *libc::__errno_location() = 0 };
        // SAFETY: `stream` is open until the `closedir` below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let err = std::io::Error::last_os_error();
            break match err.raw_os_error() {
                Some(0) => Ok(()),
                _ => Err(Unreadable(format!(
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

/// The transcript of session `uuid`, opened from `projects` without
/// following a symlink anywhere below it. `Ok(None)` means no transcript has
/// been written yet.
///
/// Each project directory is opened with `O_DIRECTORY|O_NOFOLLOW`, so one that
/// is a symlink is not searched; the leaf is opened with `O_NOFOLLOW` and must
/// be a regular file, and `O_NONBLOCK` keeps a FIFO of that name from holding
/// the open. The directory-name encoding is never derived: which project
/// directory holds the session is whatever the search finds.
pub(crate) fn open_found_transcript(
    projects: &Path,
    uuid: &str,
) -> Result<Option<std::fs::File>, Unreadable> {
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::ffi::OsStrExt;
    // The uuid was validated where it was read; this only keeps it a single
    // name, so it cannot step out of a project directory whatever a caller
    // passes.
    if uuid.is_empty() || uuid.contains('/') || uuid.starts_with('.') {
        return Err(Unreadable(format!("{uuid:?} is not a session id")));
    }
    let leaf = c_name(&format!("{uuid}.jsonl"))
        .ok_or_else(|| Unreadable(format!("{uuid:?} is not a session id")))?;
    let root_name = std::ffi::CString::new(projects.as_os_str().as_bytes())
        .map_err(|_| Unreadable(format!("{} is not a path", projects.display())))?;
    let root = match open_at(
        libc::AT_FDCWD,
        &root_name,
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        Ok(fd) => fd,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(e) => {
            return Err(Unreadable(format!(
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
            // A symlink, a plain file, or a directory this cannot enter: not
            // a place a transcript is read from.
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
                return Err(Unreadable(format!(
                    "the transcript for session {uuid} could not be opened ({e})"
                )))
            }
        };
        let file = std::fs::File::from(fd);
        let meta = file.metadata().map_err(|e| {
            Unreadable(format!(
                "the transcript for session {uuid} could not be examined ({e})"
            ))
        })?;
        if !meta.is_file() {
            return Err(Unreadable(format!(
                "the transcript for session {uuid} is not a regular file"
            )));
        }
        return Ok(Some(file));
    }
    Ok(None)
}

/// What one transcript line is to a found session's conversation.
enum FoundLine {
    Record(serde_json::Value),
    /// Bookkeeping the harness wrote about itself, or a sidecar type.
    NotConversation,
    /// A conversational line without the time or identity to place it.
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
        // The transcript's own `timestamp`, carried verbatim: the phone draws
        // a time of day from it, and a record that could not be placed in
        // time never gets here.
        Some(held) => FoundLine::Record(serde_json::json!({
            "type": held.role.as_wire(),
            "message": held.message,
            "timestamp": line.get("timestamp").cloned().unwrap_or_default(),
            "typed": matches!(held.role, Role::User) && typed_by_a_person(line),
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
/// Read from the harness's own markers, measured on every transcript on the
/// machine this was written on (builds 2.1.226 to 2.1.304): a typed prompt
/// carries `promptSource: "typed"` with `origin.kind: "human"`, a
/// notification carries `origin.kind: "task-notification"` beside a
/// `promptSource` of either `"system"` or `"sdk"`, and a program's message
/// carries `promptSource: "sdk"` with no `origin`. So `origin` decides when it
/// is present, and `promptSource` otherwise.
///
/// A line with neither is read by its shape, for a build that wrote no
/// markers: a plain string that is not a compaction summary and does not open
/// with a tag (`<command-name>`, `<local-command-stdout>`,
/// `<task-notification>` and their kin). In the builds measured, the
/// unmarked lines that rule calls typed are `/compact` echoes; every other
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
/// "typed": bool}`, the timestamp as the transcript wrote it, with no
/// `tunel_origin` — what was typed into a found session is not the
/// operator's own message. `typed` is [`typed_by_a_person`], and false on
/// every assistant line. `None` for bookkeeping, sidecar lines and lines that
/// cannot be placed. The page reader classifies lines itself; this is the
/// tests' view of one line.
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
        .map_err(|e| Unreadable(format!("the transcript could not be read ({e})")))?;
    Ok(buf)
}

/// Just past the last newline before `size`: where the complete lines end.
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
/// just past it. `None` when no newline comes before `limit`.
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
        return Err(Unreadable(format!(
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

/// A page being filled to a budget.
struct Filling {
    records: Vec<serde_json::Value>,
    spent: usize,
    budget: usize,
    too_large: u64,
    unreadable_lines: u64,
}

impl Filling {
    /// Takes one line. `false` means its record does not fit beside what the
    /// page already holds, and the line is not consumed.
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
                // Cleaned before it is costed: a screenshot's base64 alone is
                // past any page's budget, and would otherwise be stepped over
                // as too long rather than shown as its one line. The cursors
                // are the raw file's line starts, so a smaller record moves
                // no page boundary that a later page depends on.
                let rec = crate::trace_images::without_images(rec);
                let cost = serde_json::to_string(&rec).map_or(usize::MAX, |s| s.len() + 1);
                if cost > self.budget {
                    // Stepped over, or no page could ever move past it.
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
/// The size is taken from `fstat` once, at entry, and nothing past it — nor
/// past [`MAX_TRANSCRIPT_BYTES`] — is read. Only complete lines are served: a
/// trailing line with no newline is still being written and `end` stops
/// before it. Every image in a record is replaced by its one-line placeholder
/// ([`crate::trace_images::without_images`]), and records are budgeted as
/// served, by serialized length plus one for the
/// separator, and a record that alone exceeds `budget` is counted in
/// `too_large` and stepped over, so a cursor always advances.
///
/// The transcript is served only if its **first** conversational line's `cwd`
/// is `expect_cwd`. Later lines are not compared: measured on real
/// transcripts, their `cwd` follows the harness's shell into subdirectories
/// while the process's own directory stays where it started. `Ok(None)` means
/// no conversational line has been written yet.
pub(crate) fn found_page(
    file: &std::fs::File,
    cursor: PageCursor,
    budget: usize,
    expect_cwd: &Path,
) -> Result<Option<FoundPage>, Unreadable> {
    let size = file
        .metadata()
        .map_err(|e| Unreadable(format!("the transcript could not be examined ({e})")))?
        .len();
    if size > MAX_TRANSCRIPT_BYTES {
        return Err(Unreadable(format!(
            "the transcript is {size} bytes, past the {MAX_TRANSCRIPT_BYTES} this will read"
        )));
    }
    let complete = complete_end(file, size)?;
    match first_cwd(file, complete)? {
        None => return Ok(None),
        Some(Some(cwd)) if Path::new(&cwd) == expect_cwd => {}
        Some(_) => {
            return Err(Unreadable(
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
                        return Err(Unreadable(format!(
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
                return Err(Unreadable(format!(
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

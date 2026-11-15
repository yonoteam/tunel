//! Reading what is inside one resident's own working directory.
//!
//! The launch picker answers `browse`; this answers `read`, and the two have
//! different jobs. `browse` offers directories under `browse_root` so somebody
//! can choose a place to start work. This offers every name under **one
//! resident's own working directory**, so the operator can look at what that
//! resident is doing to — and the file explorer on the phone is inside a
//! conversation for exactly that reason.
//!
//! Three things about it are load bearing.
//!
//! **The path boundary does not move.** [`crate::browse::resolve_within`]
//! remains the single interpreter of any device-supplied path, and nothing here
//! reads one itself. What changes is the root it is called with. A device's
//! path is *relative* to the session root and `resolve_within` refuses a
//! non-absolute path outright, so the root is prepended and the whole absolute
//! string handed over: its `..`, `.` and control-character refusals then apply
//! unchanged. Making that function accept a relative path instead would put a
//! second reading of "where does this path point" into the one place this
//! system checks anything.
//!
//! **A window is a byte range, never a range of lines.** One minified line of
//! several megabytes is routine in a resident's directory, and a window that
//! must both begin and end on a line boundary cannot advance past one: the
//! window is empty, so the next window starts where the last did, and the rail
//! on the phone is stuck there forever. Ranges are snapped outward to a UTF-8
//! character boundary instead, which is a property of the bytes and not of
//! anything the file's content can defeat.
//!
//! **What is text is decided by content.** An extension is a claim a file makes
//! about itself, and a resident's directory is full of files a model wrote.
//!
//! Nothing here is a daemon: these are pure functions over a root path, so the
//! things worth testing about them are a directory and a call.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Context;
use proto::frame::{Frame, PROTO_V};
use proto::payload::{FileEntry, FileListing, FileWindow, ServerPayload, FILE_WINDOW};

use crate::browse::resolve_within;
use crate::store::MAX_DELIVER_BYTES;

/// How much file text one window aims to carry, before it is measured against
/// what a frame will hold.
///
/// This ceiling is the **reader's**, and it is about the link and the phone: a
/// window is one frame, and a frame's payload limit is [`MAX_DELIVER_BYTES`].
/// It is deliberately well below that limit rather than at it, because the same
/// text can serialize to six times its own length (see [`fits_in_a_frame`]) and
/// a target set at the ceiling would spend every read shrinking back from it.
/// [`PREVIEW_MAX_BYTES`] is a different number for a different reason — that
/// one is about what a phone will hold in an iframe — and the two must not be
/// reconciled.
pub const WINDOW_TARGET_BYTES: usize = 24 * 1024;

/// The largest file that will be handed to a phone as a preview — the
/// iframe's ceiling, and the fifth of the five here.
///
/// Defined in [`proto::preview`] rather than beside the other four, because it
/// is the only one of them that **both daemons** enforce: the sender refuses a
/// file above it, and the receiver refuses a header claiming one, since the
/// handoff socket is group-reachable and "the sender checked" describes only
/// the sender that meant to. Re-exported here so it still reads as one of this
/// module's ceilings, and so there is still exactly one number.
pub use proto::preview::PREVIEW_MAX_BYTES;

/// How many names one listing carries.
///
/// This ceiling is the **listing's**, and its reason is delivery, not display:
/// a `node_modules` with tens of thousands of entries serializes past
/// [`crate::store::MAX_CHUNKED_BYTES`], where `publish` replaces the whole
/// record with the oversize marker — so the phone would be told "this record is
/// too large to send" and could never see that directory at all. Five hundred
/// names is more than anyone reads on a phone and far enough below the marker's
/// threshold that a directory of long names cannot reach it.
pub const MAX_LISTING_ENTRIES: usize = 500;

/// The largest file whose lines are counted.
///
/// This ceiling is the **line count's** alone. Finding which line a window
/// starts on means reading the file from its beginning, so the cost is paid per
/// window and grows with the offset; past this the number is simply not
/// reported and the reader shows a percentage instead. It bounds work, not
/// delivery: a file far larger than this is still windowed, and still read.
pub const LINE_COUNT_CEILING: u64 = 4 * 1024 * 1024;

/// How much of a file's head decides whether it is text at all.
///
/// This ceiling is the **text probe's**: enough to catch the header of every
/// binary format anyone keeps in a working directory, and small enough to pay
/// on every read of every file.
const TEXT_PROBE_BYTES: usize = 8 * 1024;

/// The widest correlation token and resident id a caller may stamp onto a
/// finished window.
///
/// A window is cut to fit *before* the handler fills in `model_id` and echoes
/// the device's `nonce`, so the fitting measures a payload wider than any the
/// handler can produce. One width covers both stamped fields because both are
/// held to it before they reach here: the nonce by `tunneld`'s boundary at
/// [`proto::payload::MAX_NONCE_BYTES`], and the resident id by `tunneld`'s
/// `MAX_MODEL_ID_LEN`, which `tunneld` asserts at compile time is the same
/// number. A caller that echoes a longer nonce than this has widened the frame
/// after it was measured and must refuse or trim it at the boundary instead.
pub const MAX_STAMPED_BYTES: usize = proto::payload::MAX_NONCE_BYTES;

/// The file is there and readable but is not text — the reader shows a
/// statement rather than bytes.
pub const NOT_TEXT: &str = "not_text";

/// Nothing at that path could be read: it is absent, it is not a regular file,
/// it is outside the session root, or the filesystem refused it. The distinction
/// between those goes to the operator's log and not to the device, exactly as
/// `browse` decides it: "you may not look here" and "there is nothing here" are
/// different readings of the filesystem and a device gets neither.
pub const UNREADABLE: &str = "unreadable";

/// Resolves the directory a session's explorer is rooted at.
///
/// Takes a directory, not a registry: what a resident's working directory *is*
/// belongs to the caller that holds the registry lock, and the answer must leave
/// that lock before any filesystem work begins — a slow read under the gate
/// blocks every other `with` caller, including the stop path, which writes its
/// intent to the registry before the kill.
///
/// The result is canonical, so the containment checks below compare resolved
/// paths against a resolved root. A root that is not a directory is refused
/// rather than reported empty: a session whose directory has been replaced by a
/// file is a fact the operator should be told, not one to render as a folder
/// with nothing in it.
pub fn session_root(dir: &Path) -> anyhow::Result<PathBuf> {
    let root = dir.canonicalize().with_context(|| {
        format!(
            "the session directory {} could not be resolved",
            dir.display()
        )
    })?;
    if !root.is_dir() {
        anyhow::bail!(
            "the session directory {} is not a directory",
            root.display()
        );
    }
    // Every request is resolved by prepending this root as text, so a root that
    // is not valid UTF-8 cannot be joined to one. Refused here, once, rather
    // than left to fail per request in a way that reads as the request's fault.
    if root.to_str().is_none() {
        anyhow::bail!(
            "the session directory {} is not valid UTF-8",
            root.display()
        );
    }
    Ok(root)
}

/// One directory inside a session root, as the phone reads it.
///
/// `model_id` and `nonce` are left for the caller to stamp: this module is not
/// the thing that knows which session asked or what it correlated against.
///
/// Never fails as a `Result` — a refusal is an answer with `error` set, because
/// a device that asked and heard nothing has a spinner that never stops.
pub fn listing(root: &Path, requested: &str) -> FileListing {
    let dir = match resolve(root, requested) {
        Ok(dir) => dir,
        Err(err) => {
            // The resolver's own message names where the path *resolved to*,
            // which is more than a device may be told; the operator sees it in
            // the log and the device hears about the path it asked for.
            tracing::warn!(requested, error = %err, "a device asked to list a path it may not reach");
            return refused_listing(
                requested,
                "that path is not inside this session's directory",
            );
        }
    };
    let read = match std::fs::read_dir(&dir) {
        Ok(read) => read,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a directory inside a session root could not be read");
            return refused_listing(requested, sentence_for(&err));
        }
    };

    let mut entries: Vec<FileEntry> = Vec::new();
    for entry in read {
        let Ok(entry) = entry else { continue };
        // A name that is not valid UTF-8 is left out: sent lossily it would not
        // come back the same, so asking for it would miss the real file. A name
        // the device cannot name is worse than one it never sees.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        let Some(candidate) = path.to_str() else {
            continue;
        };
        // Containment decided by the same function that will decide it when the
        // name is asked for, so a listing cannot offer a row that refuses on
        // tap. This drops a symlink pointing out of the session root, and a
        // dangling one — which cannot be canonicalised and so cannot be shown
        // to be contained at all.
        if resolve_within(root, candidate).is_err() {
            continue;
        }
        // Follows the link, unlike `DirEntry::metadata`: a link to a directory
        // is a directory to somebody tapping it.
        let md = std::fs::metadata(&path).ok();
        let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        entries.push(FileEntry {
            name,
            kind: if is_dir { "dir" } else { "file" }.to_string(),
            size: md.as_ref().map(|m| m.len()).unwrap_or(0),
            modified: md.as_ref().and_then(modified_ms).unwrap_or(0),
        });
    }

    // Folders first, then files, each alphabetically — the order the explorer
    // is drawn in. Sorted here rather than on the phone because the cap below
    // is applied to this order: a listing cut before it was ordered would drop
    // an arbitrary half of the directory instead of its tail.
    entries.sort_by(|a, b| (a.kind != "dir", &a.name).cmp(&(b.kind != "dir", &b.name)));

    let found = entries.len();
    let truncated = if found > MAX_LISTING_ENTRIES {
        entries.truncate(MAX_LISTING_ENTRIES);
        Some((found - MAX_LISTING_ENTRIES) as u64)
    } else {
        None
    };

    FileListing {
        model_id: String::new(),
        native: None,
        path: relative(root, &dir, requested),
        entries,
        truncated,
        error: None,
        nonce: None,
    }
}

/// A window of one file's text, starting at or just after `offset`.
///
/// The window is a byte range: `offset + length` is where the next one starts,
/// and that holds whatever the file contains — a run of newlines or a single
/// three-megabyte line. `offset` beyond the end of the file is not an error but
/// the end of the walk: an empty window at the end, which is also what a file of
/// no bytes answers.
///
/// `model_id` and `nonce` are left for the caller to stamp, as they are on a
/// listing.
pub fn window(root: &Path, requested: &str, offset: u64) -> FileWindow {
    let path = match resolve(root, requested) {
        Ok(path) => path,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a device asked to read a path it may not reach");
            return refused_window(requested, offset, 0, UNREADABLE);
        }
    };
    let md = match std::fs::metadata(&path) {
        Ok(md) => md,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a file inside a session root could not be examined");
            return refused_window(requested, offset, 0, UNREADABLE);
        }
    };
    // A directory, a socket or a device node is not something the reader can
    // show, and reading one is not always even bounded.
    if !md.is_file() {
        return refused_window(requested, offset, 0, UNREADABLE);
    }
    let total = md.len();
    let path_out = relative(root, &path, requested);

    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a file inside a session root could not be opened");
            return refused_window(requested, offset, total, UNREADABLE);
        }
    };
    match reads_as_text(&mut file) {
        Ok(true) => {}
        Ok(false) => return refused_window(requested, offset, total, NOT_TEXT),
        Err(err) => {
            tracing::warn!(requested, error = %err, "a file inside a session root could not be read");
            return refused_window(requested, offset, total, UNREADABLE);
        }
    }

    // Past the end is the end, not a refusal: the rail arrives here after its
    // last step and needs an answer it can stop on.
    let offset = offset.min(total);
    let raw = match read_at(&mut file, offset) {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a window of a file could not be read");
            return refused_window(requested, offset, total, UNREADABLE);
        }
    };

    // An offset landing inside a character is snapped forward to the next one.
    // The app walks by `offset + length` and never produces one, but a device
    // may send any number at all, and half a character is not text.
    let skipped = raw
        .iter()
        .take_while(|b| is_continuation(**b))
        .take(3)
        .count();
    let offset = offset + skipped as u64;
    let text = match longest_text_prefix(&raw[skipped..]) {
        Some(text) => text,
        // Valid in its first 8 KiB and not valid here: the file is binary
        // further in than the probe could see.
        None => return refused_window(requested, offset, total, NOT_TEXT),
    };
    if text.is_empty() && offset < total {
        // Nothing to send and more file left is a rail that cannot advance,
        // which is the one answer this function must never give.
        return refused_window(requested, offset, total, NOT_TEXT);
    }

    let mut answer = FileWindow {
        model_id: String::new(),
        native: None,
        path: path_out,
        total,
        offset,
        length: 0,
        // Counted before the text is cut, since it describes where the window
        // starts and not how much of it survived the fitting below.
        first_line: first_line(&mut file, total, offset),
        text: String::new(),
        refused: None,
        nonce: None,
    };
    let cut = largest_fitting_text(&answer, text);
    answer.text = text[..cut].to_string();
    answer.length = cut as u64;
    answer
}

/// Whether a device's path names a regular file inside this session root.
///
/// The operator has one path field and it does both jobs: a path naming a file
/// opens the reader, a path naming a directory lists it. Nothing on the phone
/// can tell those apart — an extension or a trailing slash is a guess about a
/// filesystem it cannot see — so the server is the party that decides, and this
/// is the question it asks to decide it.
///
/// It lives here rather than in the handler because deciding it means resolving
/// a device-supplied path, and [`resolve`] is how that is done: the same
/// interpreter, with the same refusals, that will decide containment again when
/// the file is actually read. A handler joining the root to the request itself
/// would be a second reading of "where does this path point", which is the one
/// thing this module's boundary exists to prevent.
///
/// Everything that is not a readable regular file inside the root answers
/// `false` — a directory, an absent path, a path climbing out, a socket, a
/// filesystem that will not say. Nothing is refused here: `false` only means
/// the caller asks the directory question, and [`listing`] then refuses it in
/// the vocabulary it already has. Symlinks are followed, as [`listing`] follows
/// them when it decides what to draw as a folder, so a link to a file inside
/// the root is a file to whoever typed its name.
pub fn names_a_regular_file(root: &Path, requested: &str) -> bool {
    let Ok(path) = resolve(root, requested) else {
        return false;
    };
    std::fs::metadata(&path)
        .map(|md| md.is_file())
        .unwrap_or(false)
}

/// Resolves a device's path, which is relative to the session root, through the
/// one function that interprets device-supplied paths.
///
/// The root is prepended as text rather than by `Path::join`, which would let an
/// absolute request replace the root outright. What is handed over is the whole
/// absolute string, so `resolve_within`'s refusals — `..`, `.`, control
/// characters — apply to the request unchanged, and its normalisation collapses
/// the doubled separator a request beginning with `/` leaves behind.
///
/// Public because [`crate::preview`] resolves the same kind of path — a name
/// relative to one resident's working directory — and a second copy of this
/// join would be a second reading of "where does this path point", which is
/// the one thing this module's boundary exists to prevent. A copy is also
/// where `Path::join` gets reintroduced by somebody tidying it.
pub fn resolve(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    let root_str = root
        .to_str()
        .context("a session root that is not valid UTF-8 cannot be joined to a request")?;
    resolve_within(root, &format!("{root_str}/{requested}"))
}

/// A resolved path as the device is told it: relative to the session root, with
/// `""` meaning the root itself.
///
/// An absolute path here would put a directory the phone may not reach into the
/// bytes it holds. Where the resolved path cannot be expressed relative to the
/// root — which is what a symlink resolving elsewhere inside the same tree does
/// not do, and nothing else should — what the device asked for is echoed back
/// instead of a path invented for it.
fn relative(root: &Path, resolved: &Path, requested: &str) -> String {
    match resolved.strip_prefix(root).ok().and_then(Path::to_str) {
        Some(rel) => rel.to_string(),
        None => requested.to_string(),
    }
}

fn refused_listing(requested: &str, error: &str) -> FileListing {
    FileListing {
        model_id: String::new(),
        native: None,
        // The request as asked for, since nothing resolved it.
        path: requested.to_string(),
        entries: Vec::new(),
        truncated: None,
        error: Some(error.to_string()),
        nonce: None,
    }
}

/// A window that carries a machine word instead of text.
///
/// `total` is carried where it was learned and zero where it was not, so a
/// refusal that knows how big the file is can say so — and one that never got
/// as far as looking does not invent a size.
fn refused_window(requested: &str, offset: u64, total: u64, word: &str) -> FileWindow {
    FileWindow {
        model_id: String::new(),
        native: None,
        path: requested.to_string(),
        total,
        offset,
        length: 0,
        first_line: None,
        text: String::new(),
        refused: Some(word.to_string()),
        nonce: None,
    }
}

/// What a device is told about a directory it could not read. Two readings only
/// — absent, or unreadable — because everything finer is a fact about the
/// operator's filesystem that a listing is built to withhold.
fn sentence_for(err: &std::io::Error) -> &'static str {
    match err.kind() {
        std::io::ErrorKind::NotFound => "there is nothing at that path",
        _ => "that directory could not be read",
    }
}

fn modified_ms(md: &std::fs::Metadata) -> Option<u64> {
    md.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// Whether a file's head reads as text.
///
/// Content, never the name. A NUL is the thing no text file contains and every
/// binary format does; invalid UTF-8 is the rest of it. A multi-byte character
/// straddling the end of the probe is not invalid — it is a character the probe
/// stopped inside — so it is not held against the file.
fn reads_as_text(file: &mut std::fs::File) -> std::io::Result<bool> {
    file.rewind()?;
    let mut probe = vec![0u8; TEXT_PROBE_BYTES];
    let read = fill(file, &mut probe)?;
    let probe = &probe[..read];
    if probe.contains(&0) {
        return Ok(false);
    }
    Ok(match std::str::from_utf8(probe) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none() && err.valid_up_to() > 0,
    })
}

/// The window's raw bytes: a little over the target, since the cut at the end
/// falls back to the last whole character.
fn read_at(file: &mut std::fs::File, offset: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    // Three spare bytes so that snapping a mid-character offset forward cannot
    // shorten the window below its target.
    let mut buf = vec![0u8; WINDOW_TARGET_BYTES + 3];
    let read = fill(file, &mut buf)?;
    buf.truncate(read);
    Ok(buf)
}

/// Reads until the buffer is full or the file ends. A single `read` is allowed
/// to return less than it was asked for, and a short read here would look like
/// the end of the file.
fn fill(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn is_continuation(b: u8) -> bool {
    (b & 0b1100_0000) == 0b1000_0000
}

/// The longest prefix of `raw` that is text, or `None` if it does not begin
/// with any.
///
/// A character cut in half by the end of the buffer is dropped rather than
/// refused: the next window begins where this one ends, so it is delivered
/// whole there.
fn longest_text_prefix(raw: &[u8]) -> Option<&str> {
    if raw.contains(&0) {
        return None;
    }
    match std::str::from_utf8(raw) {
        Ok(text) => Some(text),
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&raw[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

/// Which line the window starts on, 1-based, or `None` above the ceiling.
///
/// Absent rather than zero: a 1-based number has no value meaning "unknown",
/// and a reader handed one would draw the middle of a file as its opening line.
fn first_line(file: &mut std::fs::File, total: u64, offset: u64) -> Option<u64> {
    if total > LINE_COUNT_CEILING {
        return None;
    }
    file.rewind().ok()?;
    let mut left = offset;
    let mut buf = vec![0u8; 64 * 1024];
    let mut newlines = 0u64;
    while left > 0 {
        let want = buf.len().min(left as usize);
        let read = fill(file, &mut buf[..want]).ok()?;
        if read == 0 {
            break;
        }
        newlines += buf[..read].iter().filter(|b| **b == b'\n').count() as u64;
        left -= read as u64;
    }
    Some(newlines + 1)
}

/// The longest prefix of `text`, cut at a character boundary, whose window
/// still fits a frame.
///
/// A sibling of `store.rs`'s `largest_fitting_prefix` rather than a reuse of
/// it: that one is private, and it cuts a *record's* serialized body into
/// pieces that rejoin, which is a different quantity measured against a
/// different shape. What is borrowed is the technique — measure the serialized
/// result, not the raw bytes, and measure it against placeholders at least as
/// wide as the fields a later hand will stamp.
///
/// A window only grows as its text grows, so whether it fits is `true` up to
/// some prefix and `false` after: a find-the-boundary binary search over the
/// valid cut points, rather than a shrink-until-it-fits loop with no bound on
/// how many times it runs.
fn largest_fitting_text(answer: &FileWindow, text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let fits = |cut: usize| -> bool {
        let mut candidate = answer.clone();
        candidate.text = text[..cut].to_string();
        candidate.length = cut as u64;
        fits_in_a_frame(&candidate)
    };

    let boundaries: Vec<usize> = text
        .char_indices()
        .skip(1)
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();

    let first = boundaries[0];
    if !fits(first) {
        // A single character wider than the whole budget has no valid cut at
        // all. The budget is tens of kilobytes and even a fully escaped
        // character is six bytes, so this is unreachable; send it rather than
        // send a window of nothing, which is a rail that cannot advance.
        return first;
    }

    let (mut lo, mut hi) = (0usize, boundaries.len() - 1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(boundaries[mid]) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    boundaries[lo]
}

/// Whether the frame this window will travel in fits under the delivery
/// ceiling.
///
/// Measured **serialized**, because JSON escaping is not size-preserving: a
/// control character becomes six bytes, and a raw-byte budget overruns on
/// exactly the text a resident's working directory is full of.
///
/// Measured against **placeholders at least as wide as what is stamped later**,
/// for the reason `store.rs` measures a piece against `u32::MAX`: the sequence
/// is stamped in `Outbox::publish` after this module has finished, and a frame
/// measured at exactly the ceiling with `seq: 0` exceeds it the moment a real
/// sequence lands. The same holds for the resident id, the channel it goes out
/// on and the nonce echoed back — none of which this module is told.
fn fits_in_a_frame(answer: &FileWindow) -> bool {
    let mut stamped = answer.clone();
    let widest = "m".repeat(MAX_STAMPED_BYTES);
    stamped.model_id = widest.clone();
    stamped.nonce = Some(widest.clone());
    let frame = Frame {
        v: PROTO_V,
        channel: format!("trace/{widest}"),
        model_id: Some(widest),
        // The widest a `u64` field can serialize to, not the widest one that is
        // plausible: the point of a placeholder is that no later stamping can
        // make a measured frame bigger, and twenty digits costs ten bytes of a
        // fifty-six kilobyte budget.
        seq: u64::MAX,
        ts: u64::MAX,
        kind: FILE_WINDOW.to_string(),
        content_type: "application/json".to_string(),
        body: Some(stamped.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    };
    serde_json::to_string(&frame)
        .map(|s| s.len() <= MAX_DELIVER_BYTES)
        .unwrap_or(false)
}

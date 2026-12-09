//! Lists and reads files inside one resident's own working directory.
//!
//! The launch picker answers `browse`, and this module answers `read`.
//! `browse` lists directories under `browse_root` so the operator can choose
//! where to start work. This module lists every name under **one resident's
//! own working directory**, so the operator can inspect the files that
//! resident is changing. That is why the phone's file explorer is opened from
//! a conversation.
//!
//! Three properties are load-bearing.
//!
//! **Containment has one implementation.** [`crate::browse::resolve_within`]
//! remains the single interpreter of any device-supplied path, and this module
//! interprets none itself. Only the root differs. A device's path is
//! *relative* to the session root and `resolve_within` refuses a non-absolute
//! path, so the root is prepended and the whole absolute string passed to it.
//! Its `..`, `.` and control-character refusals then apply unchanged. Making
//! that function accept a relative path would add a second interpretation of a
//! path inside the system's only containment check.
//!
//! **A window is a byte range, never a range of lines.** A minified line of
//! several megabytes is routine in a resident's directory, and a window that
//! must begin and end on a line boundary cannot advance past one: the window
//! is empty, the next window starts at the same offset, and the phone's reader
//! cannot move past it. Ranges are snapped outward to a UTF-8 character
//! boundary instead, which every valid UTF-8 file provides within three bytes.
//!
//! **Whether a file is text is decided by its content.** The extension is a
//! claim the file makes about itself and is not trusted: it is only part of
//! the name, and a resident's directory holds files a model wrote and named.
//!
//! These are pure functions over a root path, not daemon code, so a test needs
//! only a directory and a call.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Context;
use proto::frame::{Frame, PROTO_V};
use proto::payload::{FileEntry, FileListing, FileWindow, ServerPayload, FILE_WINDOW};

use crate::browse::resolve_within;
use crate::store::MAX_DELIVER_BYTES;

/// The file text one window reads before it is cut to fit a frame.
///
/// This limit belongs to the **reader** and exists for the link: a window is
/// one frame, and a frame's limit is [`MAX_DELIVER_BYTES`]. It is deliberately
/// well below that limit, because text can serialize to six times its length
/// (see [`fits_in_a_frame`]), and a target at the limit would make most reads
/// search for a shorter cut. [`PREVIEW_MAX_BYTES`] is a different number for a
/// different reason (the size of one document handed to a phone), and the two
/// must not be made equal.
pub const WINDOW_TARGET_BYTES: usize = 24 * 1024;

/// The largest file handed to a phone as a preview, one document served as
/// its own HTTP response.
///
/// Defined in [`proto::preview`] rather than beside this module's other
/// limits, because it is the only one that **both daemons** enforce: the sender
/// refuses a file above it, and the receiver refuses a header claiming one.
/// The handoff socket is reachable by its group, so a sender that skipped the
/// check could reach the receiver. Re-exported here so it is listed with this
/// module's limits while remaining one constant.
pub use proto::preview::PREVIEW_MAX_BYTES;

/// The most names one listing carries.
///
/// This limit belongs to the **listing**, and exists for delivery, not
/// display: a `node_modules` with tens of thousands of entries serializes past
/// [`crate::store::MAX_CHUNKED_BYTES`], where `publish` replaces the whole
/// record with the oversize marker, and the phone could never list that
/// directory. Five hundred names is more than anyone reads on a phone and far
/// enough below the marker's threshold that a directory of long names cannot
/// reach it.
pub const MAX_LISTING_ENTRIES: usize = 500;

/// The largest file whose lines are counted.
///
/// This limit belongs to the **line count** alone. Finding a window's first
/// line means reading the file from its beginning, so the cost is paid per
/// window and grows with the offset. For a larger file no line number is
/// reported and the reader shows a percentage instead. It bounds work, not
/// delivery: a larger file is still read in windows.
pub const LINE_COUNT_CEILING: u64 = 4 * 1024 * 1024;

/// The length of a file's head that decides whether it is text.
///
/// This limit belongs to the **text probe**: long enough to include the header
/// of the binary formats a working directory commonly holds, and short enough
/// to read on every request for every file.
const TEXT_PROBE_BYTES: usize = 8 * 1024;

/// The widest correlation token and resident id a caller may set on a
/// finished window.
///
/// A window is cut to fit *before* the handler sets `model_id` and echoes the
/// device's `nonce`, so the fit is measured with both fields at this width,
/// at least as wide as any the handler can set. One width covers both fields
/// because `tunneld` limits both before they reach here: the nonce to
/// [`proto::payload::MAX_NONCE_BYTES`], and the resident id to `tunneld`'s
/// `MAX_MODEL_ID_LEN`, which `tunneld` asserts at compile time is the same
/// number. A caller that echoed a longer nonce would widen the frame after it
/// was measured, so it must refuse or trim the nonce at the boundary.
pub const MAX_STAMPED_BYTES: usize = proto::payload::MAX_NONCE_BYTES;

/// The refusal word for a readable file that is not text. The reader shows a
/// sentence instead of the bytes.
pub const NOT_TEXT: &str = "not_text";

/// The refusal word for a path that could not be read: it is absent, it is not
/// a regular file, it is outside the session root, or the filesystem refused
/// it. Which of these applied goes to the operator's log and not to the device,
/// as in `browse`: whether a path is forbidden or absent describes the
/// operator's filesystem, and the device is told neither.
pub const UNREADABLE: &str = "unreadable";

/// Resolves the directory a session's explorer is rooted at.
///
/// Takes a directory, not a registry: the caller reads the resident's working
/// directory under the registry lock and must release that lock before any
/// filesystem work begins. A slow read under the lock would block every other
/// registry caller, including the stop path, which writes its intent to the
/// registry before the kill.
///
/// The result is canonical, so the containment checks compare resolved paths
/// against a resolved root. A root that is not a directory is refused rather
/// than listed as empty: the operator should be told that a session's
/// directory has been replaced by a file, not shown an empty folder.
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
    // is not valid UTF-8 cannot be joined to one. It is refused here, once,
    // rather than failing on every request with an error that blames the
    // request.
    if root.to_str().is_none() {
        anyhow::bail!(
            "the session directory {} is not valid UTF-8",
            root.display()
        );
    }
    Ok(root)
}

/// The listing of one directory inside a session root.
///
/// `model_id` and `nonce` are left empty for the caller to set: this module is
/// not given the requesting session or its correlation token.
///
/// Returns no `Result`: a refusal is a listing with `error` set, because a
/// device that receives no answer shows a spinner that never stops.
pub fn listing(root: &Path, requested: &str) -> FileListing {
    let dir = match resolve(root, requested) {
        Ok(dir) => dir,
        Err(err) => {
            // The resolver's message names where the path *resolved to*, which
            // the device must not be told. It goes to the operator's log, and
            // the device's answer names only the requested path.
            tracing::warn!(requested, error = %err, "a device asked to list a path it may not reach");
            return refused_listing(requested, OUTSIDE_SESSION);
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
        // A name that is not valid UTF-8 is omitted: sent lossily, it would not
        // round-trip, and a request for it would miss the real file. An entry
        // the device cannot request is worse than an omitted one.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        let Some(candidate) = path.to_str() else {
            continue;
        };
        // Containment is decided by the same function that decides it when the
        // name is requested, so a listing cannot offer a row that is refused
        // when tapped. This drops a symlink pointing out of the session root,
        // and a dangling one, which cannot be canonicalised and so cannot be
        // shown to be contained.
        if resolve_within(root, candidate).is_err() {
            continue;
        }
        // Follows the link, unlike `DirEntry::metadata`, so a link to a
        // directory is listed and opened as a directory.
        let md = std::fs::metadata(&path).ok();
        let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        entries.push(FileEntry {
            name,
            kind: if is_dir { "dir" } else { "file" }.to_string(),
            size: md.as_ref().map(|m| m.len()).unwrap_or(0),
            modified: md.as_ref().and_then(modified_ms).unwrap_or(0),
        });
    }

    // Folders first, then files, each alphabetically, the order the explorer
    // draws. Sorted here rather than on the phone because the cap below is
    // applied in this order: a listing cut before sorting would drop arbitrary
    // entries instead of the tail.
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
/// The window is a byte range: the next one starts at `offset + length`,
/// whatever the file contains, a run of newlines or a single three-megabyte
/// line. An `offset` beyond the end of the file is not an error: the answer is
/// an empty window at the end, the same answer an empty file receives.
///
/// `model_id` and `nonce` are left empty for the caller to set, as on a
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
    // The reader cannot show a directory, a socket or a device node, and a
    // read from some of them never reaches an end.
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

    // An offset past the end is clamped, not refused: the reader requests
    // that offset after its last window and needs an answer to stop on.
    let offset = offset.min(total);
    let raw = match read_at(&mut file, offset) {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(requested, error = %err, "a window of a file could not be read");
            return refused_window(requested, offset, total, UNREADABLE);
        }
    };

    // An offset inside a character is moved forward to the next character.
    // The app advances by `offset + length` and never sends such an offset, but
    // a device may send any number, and part of a character is not text.
    let skipped = raw
        .iter()
        .take_while(|b| is_continuation(**b))
        .take(3)
        .count();
    let offset = offset + skipped as u64;
    let text = match longest_text_prefix(&raw[skipped..]) {
        Some(text) => text,
        // The probe found text in the first `TEXT_PROBE_BYTES` but this window
        // is not text: the file becomes binary past the probe.
        None => return refused_window(requested, offset, total, NOT_TEXT),
    };
    if text.is_empty() && offset < total {
        // An empty window before the end of the file would leave the reader
        // requesting the same offset forever, so it is refused instead.
        return refused_window(requested, offset, total, NOT_TEXT);
    }

    let mut answer = FileWindow {
        model_id: String::new(),
        native: None,
        path: path_out,
        total,
        offset,
        length: 0,
        // Counted before the text is cut, since it depends only on where the
        // window starts.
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
/// The operator's single path field opens the reader for a file and lists a
/// directory. The phone cannot tell the two apart, since an extension or a
/// trailing slash is a guess about a filesystem it cannot inspect, so the
/// server decides with this function.
///
/// It is defined here rather than in the handler because the decision
/// resolves a device-supplied path, through [`resolve`]: the same interpreter,
/// with the same refusals, that checks containment again when the file is
/// read. A handler joining the root to the request itself would add a second
/// interpretation of the path, which this module's boundary exists to prevent.
///
/// Every path that is not a regular file inside the root returns `false`: a
/// directory, an absent path, a path leaving the root, a socket, a path whose
/// metadata cannot be read. Nothing is refused here. `false` makes the caller
/// request a listing, and [`listing`] then refuses with its own messages.
/// Symlinks are followed, as [`listing`] follows them when it marks a folder,
/// so a link to a file inside the root counts as a file.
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
/// absolute request replace the root. The whole absolute string is passed on,
/// so `resolve_within`'s refusals (`..`, `.`, control characters) apply to the
/// request unchanged, and its normalisation collapses the doubled separator
/// left by a request beginning with `/`.
///
/// A second copy of this join elsewhere in the crate would be a second
/// interpretation of the path, which this module's boundary exists to prevent,
/// and a copy could be rewritten with `Path::join`.
pub(crate) fn resolve(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    let root_str = root
        .to_str()
        .context("a session root that is not valid UTF-8 cannot be joined to a request")?;
    resolve_within(root, &format!("{root_str}/{requested}"))
}

/// A resolved path as sent to the device: relative to the session root, with
/// `""` meaning the root itself.
///
/// An absolute path would send the device the name of a directory outside its
/// reach. A path that passed containment always has the root as a prefix, a
/// symlink resolving elsewhere inside the root included. If it does not, the
/// requested path is echoed back rather than a constructed one.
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
        // The requested path, since it did not resolve.
        path: requested.to_string(),
        entries: Vec::new(),
        truncated: None,
        error: Some(error.to_string()),
        nonce: None,
    }
}

/// `total` is the file size when it was read before the refusal and zero when
/// it was not, so a refusal reports a size only when it measured one.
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

/// The error a listing carries for a path that resolves outside the
/// session's directory. The app maps it to its own words, so its text is
/// pinned by a generated file the app's tests read.
pub const OUTSIDE_SESSION: &str = "that path is not inside this session's directory";
/// The error a listing carries for a directory that does not exist.
pub const NOTHING_THERE: &str = "there is nothing at that path";
/// The error a listing carries for a directory that exists but could not be
/// read.
pub const DIRECTORY_UNREADABLE: &str = "that directory could not be read";

/// The sentence a device receives for a directory that could not be read.
/// There are only two, absent or unreadable, because any finer distinction
/// describes the operator's filesystem, which a listing withholds.
fn sentence_for(err: &std::io::Error) -> &'static str {
    match err.kind() {
        std::io::ErrorKind::NotFound => NOTHING_THERE,
        _ => DIRECTORY_UNREADABLE,
    }
}

fn modified_ms(md: &std::fs::Metadata) -> Option<u64> {
    md.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// Whether a file's head is text, judged by content, never by the name.
///
/// A NUL byte marks binary: text files do not contain one and common binary
/// formats do. Invalid UTF-8 also marks binary. A multi-byte character cut by
/// the end of the probe is not invalid, so it does not mark the file binary.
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

/// The window's raw bytes, slightly more than the target, since the end is
/// later cut back to the last whole character.
fn read_at(file: &mut std::fs::File, offset: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    // Three spare bytes so that snapping a mid-character offset forward cannot
    // shorten the window below its target.
    let mut buf = vec![0u8; WINDOW_TARGET_BYTES + 3];
    let read = fill(file, &mut buf)?;
    buf.truncate(read);
    Ok(buf)
}

/// A single `read` may return
/// fewer bytes than requested, and a short read would look like the end of the
/// file.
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

/// The longest prefix of `raw` that is text, or `None` when `raw` contains a
/// NUL or invalid UTF-8.
///
/// A character cut by the end of the buffer is dropped rather than refused:
/// the next window begins where this one ends, so the character is delivered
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

/// The 1-based line the window starts on, or `None` for a file above
/// [`LINE_COUNT_CEILING`].
///
/// `None` rather than zero: a 1-based number has no value meaning "unknown",
/// and a reader given a number would label the middle of a file as its start.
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

/// The length of the longest prefix of `text`, cut at a character boundary,
/// whose window still fits a frame.
///
/// Similar to `largest_fitting_prefix` in `store.rs` but not shared with it:
/// that one is private, and it cuts a *record's* serialized body into pieces
/// that rejoin, measured against a different frame shape. Both use the same
/// method: measure the serialized result rather than the raw bytes, with
/// placeholders at least as wide as the fields set later.
///
/// A window's size grows with its text, so the fit test is `true` up to some
/// prefix and `false` after it. A binary search over the valid cut points
/// finds that boundary in a bounded number of steps, unlike a
/// shrink-until-it-fits loop.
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
        // A single character wider than the whole budget has no valid cut. The
        // budget is tens of kilobytes and a fully escaped character is six
        // bytes, so this does not occur. The character is sent anyway, because
        // an empty window would leave the reader unable to advance.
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

/// Whether the frame carrying this window fits under [`MAX_DELIVER_BYTES`].
///
/// Measured **serialized**, because JSON escaping changes the size: a control
/// character becomes six bytes, and a raw-byte budget would overrun on text
/// that contains many of them.
///
/// Measured with **placeholders at least as wide as the fields set later**,
/// for the reason `store.rs` measures a piece with `u32::MAX`: the sequence is
/// set in `Outbox::publish` after this module returns, and a frame measured at
/// exactly the limit with `seq: 0` would exceed it once a real sequence is
/// set. The same holds for the resident id, the channel and the echoed nonce,
/// none of which this module is given.
fn fits_in_a_frame(answer: &FileWindow) -> bool {
    let mut stamped = answer.clone();
    let widest = "m".repeat(MAX_STAMPED_BYTES);
    stamped.model_id = widest.clone();
    stamped.nonce = Some(widest.clone());
    let frame = Frame {
        v: PROTO_V,
        channel: format!("trace/{widest}"),
        model_id: Some(widest),
        // The widest a `u64` can serialize to, not the widest plausible value,
        // so no value set later can make the measured frame larger. Twenty
        // digits cost about ten bytes more of a fifty-six kilobyte budget.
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

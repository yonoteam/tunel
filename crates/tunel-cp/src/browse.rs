//! The filesystem paths a device may name to the control plane.
//!
//! Every path a phone sends passes through `resolve_within`, and no other code
//! in the control plane interprets a device-supplied path.
//!
//! Four rules, in the order they are applied. First, a request may contain
//! only plain names, with no `..`, no `.` and no control characters. The app
//! builds its paths from listings this module produced, and `read_dir_names`
//! offers only names that `resolve_within` accepts, so both use one rule
//! instead of two copies kept in sync. The result is also written into a
//! systemd unit file, where a newline would start a new line. Second, the
//! accepted path is normalised to exactly those components before any syscall
//! reads it, so the kernel receives no empty component it would interpret
//! differently: a trailing slash makes it resolve a symlink that the walk
//! needs to examine. Third, containment is decided on a canonicalised path,
//! so a symlink is resolved before the check. Fourth, a component that cannot
//! be examined is refused, never treated as absent.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// Decides whether `candidate` is the browsable root, or lies inside it.
///
/// `root` need not be canonical, it is canonicalised here. `candidate` must
/// already be absolute *and* canonical (the result of `canonicalize()`),
/// because this function only compares components and resolves no symlinks
/// in it. For an uncanonicalised candidate the result is meaningless.
///
/// The error message names the *resolved* candidate, which a device must not
/// be told: it is where a symlink points, and a listing deliberately omits
/// links that leave the root. A caller answering a device logs this message
/// and reports the path the device asked for instead.
pub fn within_root(root: &Path, candidate: &Path) -> anyhow::Result<()> {
    let root = root.canonicalize().with_context(|| {
        format!(
            "the browsable root {} could not be resolved",
            root.display()
        )
    })?;
    // Compared by component, never as a string prefix: `<root>2` is not inside
    // `<root>` although its text begins with the text of `<root>`.
    // `Path::starts_with` is also true when `candidate == root`.
    if candidate.starts_with(&root) {
        return Ok(());
    }
    anyhow::bail!(
        "{} is outside the browsable root {}",
        candidate.display(),
        root.display()
    );
}

/// A device-supplied path that resolved outside the browsable root.
///
/// A separate type so that a launch can distinguish this refusal from the
/// others and word it for the operator. Its message names the path asked for,
/// never the resolved path (see [`resolve_within`]).
#[derive(Debug)]
pub struct OutsideRoot {
    pub asked: String,
}

impl std::fmt::Display for OutsideRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is outside the browsable root", self.asked)
    }
}
impl std::error::Error for OutsideRoot {}

/// Resolves a device-supplied path against the browsable root.
///
/// An empty `requested` means the root itself. A client starts browsing with
/// an empty path and learns the root from the resolved path returned, so it
/// never assumes or hardcodes one.
///
/// The returned path is not necessarily a directory. A plain file resolves
/// too, and a launch may resolve a path that does not exist yet and so cannot
/// be checked. A caller that requires a directory checks separately.
///
/// Anything but a plain absolute name is refused: a `..` or `.` component, or
/// any ASCII control character. A trailing or doubled slash is accepted and
/// normalised away (`foo/` names `foo`), so the path passed to the filesystem
/// holds only the components checked above.
///
/// The path need not exist, because a launch may create it. Containment is
/// therefore decided on the deepest ancestor that *does* exist, canonicalised
/// so that a symlink anywhere along it is resolved before the check, and the
/// non-existent tail is appended again afterwards. A dangling symlink counts
/// as existing, so it is canonicalised and refused, not accepted as a free
/// name below the root. The normalisation protects this: with a trailing
/// slash the kernel reports on the link's *target*, so a dangling link would
/// read as absent.
///
/// The result describes the filesystem at the moment it was read. A caller
/// that then creates or opens the path must allow for changes since, and
/// closing that window is the caller's responsibility.
pub fn resolve_within(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    let root = root.canonicalize().with_context(|| {
        format!(
            "the browsable root {} could not be resolved",
            root.display()
        )
    })?;
    if requested.is_empty() {
        return Ok(root);
    }
    // The refusals below name the path as the device sent it, never the
    // resolved path.
    let asked = requested;
    // A control character cannot be written into a unit file: NUL cannot be
    // passed to a syscall, and a newline would end the `ReadWritePaths=` line
    // and start a line of the sender's choosing.
    if requested.chars().any(|c| c.is_ascii_control()) {
        anyhow::bail!("a path may not contain a control character: {requested:?}");
    }
    if !requested.starts_with('/') {
        anyhow::bail!("a path must be absolute: {requested}");
    }
    // Only plain names, checked explicitly instead of relying on how the walk
    // below treats them. Containment of a `..` cannot be judged from the
    // deepest existing ancestor, and a `.` is refused rather than silently
    // accepted. The scan is on the text, not on `Path::components`, which
    // drops a `.` and so cannot refuse one.
    for part in requested.split('/') {
        if part == "." || part == ".." {
            anyhow::bail!("a path may only name plain components: {requested}");
        }
    }
    // Normalised before any syscall reads it, because the kernel treats an
    // empty component differently. `split` above accepts one, so a trailing or
    // doubled slash would otherwise reach the walk unchanged. POSIX makes a
    // trailing slash force resolution of a symlink, so
    // `lstat("<root>/dangle/")` on a dangling link reports the missing
    // *target* with `ENOENT`. The walk would treat the link as absent, add it
    // to the tail of names to be created and never canonicalise it, returning
    // a path that resolves wherever the link points once its target exists.
    // Rebuilding from `components` removes the empty parts without loss:
    // `.` and `..` were refused above, so only a `RootDir` followed by plain
    // names remains.
    let requested: PathBuf = Path::new(requested).components().collect();
    let requested = requested.as_path();

    // Walks up to the deepest existing ancestor, collecting the missing names.
    let mut existing = requested.to_path_buf();
    let mut tail: Vec<PathBuf> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            // An entry exists, possibly a symlink, which is why the check uses
            // `symlink_metadata` and not `exists`. Canonicalising it below
            // resolves the link and puts the target through the containment
            // check. A dangling link fails to canonicalise and is refused.
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Permission denied, a symlink loop or any other error: the
            // component cannot be examined, so it is refused rather than added
            // to the tail as though it were absent.
            //
            // The errno goes to the operator's log, not to the device. It
            // distinguishes "permission denied" from "does not exist", which
            // discloses filesystem state outside the root's listing. The app
            // is told only that the path was refused.
            Err(e) => {
                tracing::warn!(
                    requested = asked,
                    component = %existing.display(),
                    error = %e,
                    "a component of a device-supplied path could not be examined"
                );
                anyhow::bail!("{asked} could not be examined, so it is refused");
            }
        }
        let name = existing.file_name().map(PathBuf::from);
        let parent = existing.parent().map(Path::to_path_buf);
        // Unreachable, and kept anyway. The only absolute path without a file
        // name is `/`, and `lstat("/")` cannot report NotFound, so the loop
        // breaks before reaching `/`. If that ever changes, refusing is the
        // only safe result: an unwrap would panic, and continuing without a
        // name would build an incomplete path.
        let (Some(name), Some(parent)) = (name, parent) else {
            anyhow::bail!("{} cannot be resolved", requested.display());
        };
        tail.push(name);
        existing = parent;
    }

    let existing = existing
        .canonicalize()
        .with_context(|| format!("{} could not be resolved", existing.display()))?;
    // The device is told the path it asked for. The message from
    // `within_root` names the *resolved* target, and a symlink's target is
    // exactly what `read_dir_names` omits from a listing, so returning it
    // would disclose what the listing withholds. The full message, target
    // included, goes to the operator's log.
    if let Err(e) = within_root(&root, &existing) {
        tracing::warn!(
            requested = asked,
            resolved = %existing.display(),
            error = %e,
            "a device-supplied path resolved outside the browsable root"
        );
        return Err(OutsideRoot {
            asked: asked.to_string(),
        }
        .into());
    }

    // Every name in the tail came from `file_name`, and the request holds only
    // plain components, so appending cannot leave the contained path.
    let mut out = existing;
    for name in tail.into_iter().rev() {
        out.push(name);
    }
    Ok(out)
}

/// The directory names directly inside `dir`, sorted.
///
/// `root` is the browsable root containing `dir` (`dir` itself, or an
/// ancestor). Every name returned is one that `resolve_within(root, ...)`
/// accepts for the corresponding path under `dir`. That function is called
/// here rather than reimplemented, so the two cannot diverge. A name with a
/// control character and a symlink that resolves outside `root` are
/// therefore both omitted.
///
/// Only directories are listed, because a listing is for choosing where to
/// launch and files would clutter a phone screen. Names starting with a dot
/// are skipped, so `.git` is never offered as a launch target. An entry that
/// cannot be read is skipped rather than failing the whole listing.
///
/// A name that is not valid UTF-8 is skipped too. A lossy conversion would not
/// round-trip, so a request for it would miss the real directory and, on a
/// launch that creates its directory, create a similarly named one beside it.
/// Omitting the name avoids that.
pub fn read_dir_names(root: &Path, dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // `path.is_dir()` follows a symlink, so a link to a directory is
        // offered, but only after `resolve_within` below confirms that its
        // target stays inside the root and that a request can carry its name.
        if !path.is_dir() {
            continue;
        }
        let Some(candidate) = path.to_str() else {
            continue;
        };
        if resolve_within(root, candidate).is_err() {
            continue;
        }
        names.push(name);
    }
    names.sort();
    Ok(names)
}

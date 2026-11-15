//! Where a device may point the control plane on the filesystem.
//!
//! Everything a phone sends as a path passes through `resolve_within`, and
//! nothing else in the control plane interprets a device-supplied path.
//!
//! Four rules, in the order they are applied. A request may only spell plain
//! names — no `..`, no `.`, no control characters — because the app builds its
//! paths from listings this module produced, and `read_dir_names` only offers
//! a name `resolve_within` would go on to accept, so the two agree by
//! construction rather than by two copies of the same rule staying in sync.
//! The result is also bound for a systemd unit file, where a newline would
//! start a line of its own. What survives that is then normalised to exactly
//! those components before any syscall reads it, so no empty component is
//! left for the kernel to read differently than this module does — a
//! trailing slash would make it resolve a symlink the walk means to examine.
//! Containment is decided on a canonicalised path, so a symlink is resolved
//! before the check rather than after it. And a component that cannot be
//! examined at all is refused: "I cannot tell what is here" is never read as
//! "nothing is here".

use std::path::{Path, PathBuf};

use anyhow::Context;

/// Decides whether `candidate` is the browsable root, or lies inside it.
///
/// `root` need not be canonical; it is canonicalised here. `candidate` must
/// already be absolute *and* canonical — the caller passes the result of
/// `canonicalize()` — because this function does not resolve symlinks in it;
/// it only compares components. Passing an uncanonicalised candidate asks a
/// question this function cannot answer.
///
/// Its refusal names the *resolved* candidate, which is more than a device may
/// be told — that is where a symlink points, and a listing deliberately omits
/// links that leave the root. A caller answering a device logs this message and
/// tells the device about the path it asked for instead.
pub fn within_root(root: &Path, candidate: &Path) -> anyhow::Result<()> {
    let root = root.canonicalize().with_context(|| {
        format!(
            "the browsable root {} could not be resolved",
            root.display()
        )
    })?;
    // Component-wise, never a string prefix: `<root>2` is not inside `<root>`
    // even though the text of one begins with the text of the other.
    // `Path::starts_with` compares components and is already true when
    // `candidate == root`, so there is nothing further to check for that case.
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
/// Its own type so a launch can tell this refusal from the others and answer
/// it in the operator's words; what it says names what was asked for, never
/// what it resolved to (see [`resolve_within`]).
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
/// An empty `requested` means the root itself: that is how a client asks to
/// start browsing without ever being told the root in advance. It must not
/// assume or hardcode one — it asks with an empty path and learns where the
/// root turned out to be from the resolved path this function hands back.
///
/// This function does not promise the returned path is a directory — a plain
/// file resolves too, since a launch may legitimately resolve a path that
/// does not exist yet and so cannot be checked. A caller that requires a
/// directory must check separately.
///
/// Anything but a plain absolute name is refused outright: a `..` or `.`
/// component, and any ASCII control character. A trailing or doubled slash is
/// accepted and normalised away — `foo/` names `foo` — so that the path the
/// filesystem is asked about holds nothing but the components checked above.
///
/// The path need not exist, because a launch may create it. Containment is
/// therefore decided on the deepest ancestor that *does* exist —
/// canonicalised, so a symlink anywhere along it is resolved before the check
/// rather than after it — and the non-existent tail is re-appended afterwards.
/// A dangling symlink counts as existing, so it is canonicalised and refused
/// rather than passed off as a name below the root that nothing occupies yet.
/// This is what the normalisation protects: a trailing slash makes the kernel
/// answer for the link's *target*, which would report the dangling link absent.
///
/// The answer is a claim about the filesystem at the moment it was read. A
/// caller that goes on to create or open the path must not assume nothing has
/// changed since; closing that window is the caller's problem, not this
/// function's.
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
    // Kept for the refusals below: everything they tell the device is said in
    // terms of what it asked for, never in terms of what the path resolved to.
    let asked = requested;
    // A control character cannot be written into a unit file: NUL never
    // reaches a syscall at all, and a newline would end the `ReadWritePaths=`
    // line and begin whatever the sender chose to put next.
    if requested.chars().any(|c| c.is_ascii_control()) {
        anyhow::bail!("a path may not contain a control character: {requested:?}");
    }
    if !requested.starts_with('/') {
        anyhow::bail!("a path must be absolute: {requested}");
    }
    // Only plain names, stated here rather than left to emerge from how the
    // walk below happens to handle them. A `..` cannot be judged by where the
    // deepest existing ancestor of the path sits, and a `.` the client did not
    // write into its request should not be silently accepted either. The scan is
    // on the text and not on `Path::components`, which drops a `.` on the way
    // through and so cannot refuse one.
    for part in requested.split('/') {
        if part == "." || part == ".." {
            anyhow::bail!("a path may only name plain components: {requested}");
        }
    }
    // Normalised before any syscall reads it, because an empty component is not
    // nothing to the kernel. `split` above accepts one, so a trailing or
    // doubled slash would otherwise survive verbatim into the walk — and POSIX
    // makes a trailing slash force resolution of a symlink, so
    // `lstat("<root>/dangle/")` on a dangling link answers for the missing
    // *target* with `ENOENT`. The walk would read that as "nothing is here",
    // file the link away as a name to be created, and never canonicalise it —
    // handing back a path that resolves wherever the link points once its
    // target exists. Rebuilding from `components` removes the empty parts, and
    // is lossless: `.` and `..` were refused just above, so what is left is a
    // `RootDir` followed by plain names.
    let requested: PathBuf = Path::new(requested).components().collect();
    let requested = requested.as_path();

    // Up to the deepest existing ancestor, collecting what does not exist yet.
    let mut existing = requested.to_path_buf();
    let mut tail: Vec<PathBuf> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            // Something is here — including a symlink, which is why the check
            // is on `symlink_metadata` and not on `exists`. Canonicalising it
            // below resolves the link and submits the target to the
            // containment check; a dangling one fails to canonicalise and is
            // refused there.
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Denied, a symlink loop, anything else: the component cannot be
            // examined, so nothing about it can be asserted. Refuse rather
            // than carry it into the tail as though it were absent.
            //
            // The errno goes to the log, not to the device: it distinguishes
            // "you may not look here" from "there is nothing here", which is a
            // reading of the filesystem outside the root's listing that the
            // device has no business getting. The operator needs it and can see
            // it; the app only needs to know the path was refused.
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
        // Unreachable by construction, and kept anyway. The only absolute path
        // without a file name is `/`, and `lstat("/")` cannot report NotFound,
        // so the loop always breaks before `/` is reached. Should that ever stop
        // holding, refusing is the only safe answer: an unwrap would panic, and
        // carrying on without a name would build a path out of nothing.
        let (Some(name), Some(parent)) = (name, parent) else {
            anyhow::bail!("{} cannot be resolved", requested.display());
        };
        tail.push(name);
        existing = parent;
    }

    let existing = existing
        .canonicalize()
        .with_context(|| format!("{} could not be resolved", existing.display()))?;
    // What the device is told names what it asked for. `within_root`'s own
    // message names the *resolved* target, and a symlink's target is precisely
    // what `read_dir_names` leaves out of a listing — answering a refusal with
    // it would hand back the one fact the listing was built to withhold. The
    // whole of it, target included, goes to the log where an operator sees it.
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

    // Every name in the tail came from `file_name`, and the request was already
    // checked to hold plain components only, so appending cannot climb back
    // out of the path just found to be contained.
    let mut out = existing;
    for name in tail.into_iter().rev() {
        out.push(name);
    }
    Ok(out)
}

/// The directory names directly inside `dir`, sorted.
///
/// `root` is the browsable root `dir` sits under (`dir` itself, or somewhere
/// beneath it). Every name returned is one `resolve_within(root, ...)` would
/// go on to accept for the corresponding path under `dir` — that check is
/// reused here rather than reimplemented, so the two cannot drift apart. A
/// name with a control character in it and a symlink that resolves outside
/// `root` are therefore both left off, not merely a directory link followed
/// blindly and offered.
///
/// Directories only: a listing exists so somebody can choose a place to launch,
/// and files are noise on a phone screen. Dotted names are skipped — offering
/// `.git` as a launch target is worse than useless. An entry that cannot be
/// read is skipped rather than failing the whole listing.
///
/// A name that is not valid UTF-8 is skipped too. Sent lossily it would not
/// come back the same, so asking for it would miss the real directory and, on a
/// launch that creates, make a lookalike beside it. A name the client cannot
/// name is worse than one it never sees.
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
        // offered — but only once `resolve_within` below has agreed that
        // descending into it stays inside the root and that its name is one a
        // request could actually carry.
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

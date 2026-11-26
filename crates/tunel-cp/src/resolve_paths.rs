//! Resolves candidate path links against the disk on every request, without
//! keeping an index.
//!
//! Lexical normalisation only chooses which path to look up.
//! [`crate::read::resolve`] decides whether that path is inside the file root.
use std::path::{Path, PathBuf};

use proto::payload::ResolvedPath;

/// Bounds one suffix search's work, independently of the number of candidates.
/// Host measurements on 12 November 2026, using this Rust walk and 32 absent
/// suffix candidates in an optimized probe, with the skip list below:
///
/// | root | cap | idle entries/ms | eight busy loops entries/ms |
/// | --- | ---: | ---: | ---: |
/// | ~/Programs/tunel | 50k | 9054/17.914 | 9054/29.559 |
/// | same | 100k | 9054/26.633 | 9054/27.861 |
/// | same | 150k | 9054/19.466 | 9054/27.824 |
/// | ~/Programs | 50k | 50000/89.100 | 50000/152.319 |
/// | same | 100k | 100000/163.360 | 100000/303.392 |
/// | same | 150k | 150000/247.731 | 150000/471.044 |
///
/// The largest measured cap took under half a second, within one third of the
/// phone's 10000 ms answer deadline. A walk that stops at the cap never
/// decides that a match is unique.
pub const RESOLVE_WALK_MAX_ENTRIES: usize = 150_000;

/// The skip list used when the walk was measured. Only the suffix walk skips
/// these directories. An exact spelling still resolves a file inside them.
pub const RESOLVE_SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    ".worktrees",
    "__pycache__",
    ".venv",
    ".cache",
    ".npm",
    ".cargo",
    ".rustup",
    "micromamba",
    ".local",
    ".mozilla",
    "snap",
    "tmp",
];

/// Why the real resolution did or did not find a link. Not sent on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveReason {
    Found,
    Absent,
    Ambiguous,
    Cap,
    Unreadable,
    Outside,
}

/// Removes a trailing `:N`, `:N-M` or `:N:C`, without interpreting the file
/// name.
pub fn strip_line_suffix(s: &str) -> &str {
    let Some((head, tail)) = s.rsplit_once(':') else {
        return s;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if digits(tail) {
        if let Some((path, line)) = head.rsplit_once(':') {
            if digits(line) {
                return path;
            }
        }
        return head;
    }
    if let Some((start, end)) = tail.split_once('-') {
        if digits(start) && digits(end) {
            return head;
        }
    }
    s
}

type Resolution = (Option<String>, ResolveReason);

/// Resolves the candidates in order, with at most one bounded walk per call.
/// A root that `read::session_root` refuses yields no links, as a refused
/// session read does.
pub fn resolve_candidates(root: &Path, candidates: &[String]) -> Vec<Resolution> {
    let Ok(root) = crate::read::session_root(root) else {
        return vec![(None, ResolveReason::Unreadable); candidates.len()];
    };
    let git_root = root.ancestors().find(|dir| dir.join(".git").exists());
    let mut results = vec![(None, ResolveReason::Absent); candidates.len()];
    let mut pending = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let candidate = strip_line_suffix(candidate);
        let requested = if candidate.starts_with('/') {
            // An absolute spelling that climbs above `/`, or that normalises
            // to somewhere outside the root, is outside and never searched.
            let Some(relative) = normalise(candidate)
                .as_deref()
                .and_then(|absolute| lexical_relative(&root, absolute))
                .map(str::to_string)
            else {
                results[index] = (None, ResolveReason::Outside);
                continue;
            };
            Some(relative)
        } else {
            normalise(candidate)
        };
        if let Some(path) = requested
            .as_deref()
            .and_then(|requested| regular_file(&root, requested))
        {
            results[index] = answer_for(&root, &path);
            continue;
        }
        // An absolute spelling is tried here by its root-relative tail. A
        // relative one is normalised against the git root, so its `..` may
        // not climb above that root.
        let git_spelling = if candidate.starts_with('/') {
            requested.as_deref()
        } else {
            Some(candidate)
        };
        if let (Some(git_root), Some(spelling)) = (git_root, git_spelling) {
            // This only chooses a root-relative spelling. The file and its
            // containment are still checked by the read interpreter below.
            let absolute = normalise(&format!("{}/{spelling}", git_root.display()));
            if let Some(relative) = absolute
                .as_deref()
                .filter(|absolute| Path::new(absolute).starts_with(git_root))
                .and_then(|absolute| lexical_relative(&root, absolute))
            {
                if let Some(path) = regular_file(&root, relative) {
                    results[index] = answer_for(&root, &path);
                    continue;
                }
            }
        }
        // A spelling that climbs above the root has no suffix to search for.
        if let Some(requested) = requested.filter(|requested| suffix_candidate(requested)) {
            pending.push((index, requested));
        }
    }
    if pending.is_empty() {
        return results;
    }

    // Two matches are enough to show ambiguity, so each candidate stops
    // collecting at two. Nothing is reused by the next call, because a file
    // created between draws changes the answer.
    let mut hits: Vec<Vec<PathBuf>> = vec![Vec::new(); pending.len()];
    let pending: Vec<(usize, &str)> = pending
        .iter()
        .map(|(index, requested)| (*index, requested.as_str()))
        .collect();
    let complete = walk(&root, |relative| {
        for ((_, candidate), matches) in pending.iter().zip(&mut hits) {
            if matches.len() < 2 && suffix_matches(relative, candidate) {
                matches.push(relative.to_path_buf());
            }
        }
    });
    for ((index, _), matches) in pending.into_iter().zip(hits) {
        results[index] = match complete {
            Err(reason) => (None, reason),
            Ok(()) => match matches.as_slice() {
                [] => (None, ResolveReason::Absent),
                [relative] => relative
                    .to_str()
                    .and_then(|relative| regular_file(&root, relative))
                    .map(|path| answer_for(&root, &path))
                    .unwrap_or((None, ResolveReason::Absent)),
                _ => (None, ResolveReason::Ambiguous),
            },
        };
    }
    results
}

/// Remove `.` and empty components and apply `..` lexically, keeping a
/// leading `/`. A `..` with nothing left to remove climbs above the start of
/// the spelling, and the result is `None`. This decides only the spelling.
/// `read::resolve` remains the only check of where it lands on disk.
fn normalise(spelling: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in spelling.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    let joined = parts.join("/");
    Some(if spelling.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    })
}

/// A lexical prefix removal on a spelling `normalise` has already cleaned.
/// `Path::strip_prefix` is avoided so that no component is reinterpreted.
fn lexical_relative<'a>(root: &Path, absolute: &'a str) -> Option<&'a str> {
    let prefix = root.to_str()?;
    if prefix == "/" {
        return absolute.strip_prefix('/');
    }
    let tail = absolute.strip_prefix(prefix)?;
    if tail.is_empty() {
        Some(tail)
    } else {
        tail.strip_prefix('/')
    }
}

fn regular_file(root: &Path, requested: &str) -> Option<PathBuf> {
    let path = crate::read::resolve(root, requested).ok()?;
    path.is_file().then_some(path)
}

fn answer_for(root: &Path, path: &Path) -> Resolution {
    let relative = path.strip_prefix(root).ok().and_then(Path::to_str);
    match relative.filter(|path| ResolvedPath::is_carriable(path)) {
        Some(path) => (Some(path.to_string()), ResolveReason::Found),
        None => (None, ResolveReason::Absent),
    }
}

fn suffix_candidate(candidate: &str) -> bool {
    candidate.contains('/')
        || candidate
            .rsplit_once('.')
            .is_some_and(|(name, ext)| !name.is_empty() && !ext.is_empty())
}

fn suffix_matches(relative: &Path, candidate: &str) -> bool {
    // Components are compared as `OsStr`, so a match under a non-UTF-8 parent
    // still counts towards ambiguity. Only the unique answer must convert to a
    // spelling the wire can carry.
    let mut components = relative.components().rev();
    candidate
        .rsplit('/')
        .filter(|part| !part.is_empty())
        .all(|part| {
            components
                .next()
                .is_some_and(|component| component.as_os_str() == std::ffi::OsStr::new(part))
        })
}

fn walk(root: &Path, mut visit: impl FnMut(&Path)) -> Result<(), ResolveReason> {
    let mut stack = vec![root.to_path_buf()];
    let mut entries = 0;
    let mut unreadable = false;
    while let Some(dir) = stack.pop() {
        let Ok(children) = std::fs::read_dir(&dir) else {
            unreadable = true;
            continue;
        };
        for entry in children {
            let Ok(entry) = entry else {
                unreadable = true;
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                unreadable = true;
                continue;
            };
            if kind.is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| RESOLVE_SKIP_DIRS.contains(&name))
            {
                continue;
            }
            entries += 1;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
                let path = entry.path();
                if let Ok(relative) = path.strip_prefix(root) {
                    visit(relative);
                }
            }
            if entries >= RESOLVE_WALK_MAX_ENTRIES {
                return Err(ResolveReason::Cap);
            }
        }
    }
    if unreadable {
        Err(ResolveReason::Unreadable)
    } else {
        Ok(())
    }
}

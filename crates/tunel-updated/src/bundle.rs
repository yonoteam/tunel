//! A fixed bundle layout for staged builds.
//!
//! Bundles use uncompressed tar so validation never decompresses untrusted
//! input. The validator produces a [`BundleManifest`] for other staging and
//! approval code. Installation separately extracts the validated bundle.
//!
//! Accept regular files at three exact binary paths, under `pwa/`, or at
//! `meta.json`. Reject directory entries, links, device nodes and paths
//! outside that layout. There are no install-script or configuration targets,
//! and the updater cannot replace itself. These restrictions limit the
//! operations performed by a root parser before approval. The tar library
//! still processes extension records internally, so [`HashingReader`] bounds
//! all input, including metadata buffered before entries reach validation.
//!
//! Hash raw bytes during validation so [`BundleManifest::sha256`] describes
//! the stream read, without rereading a copy that might have changed.

use std::collections::HashSet;
use std::io::{self, Read};
use std::path::{Component, Path};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use proto::update::DeployTarget;

/// The size cap limits individual binaries and PWA assets. Oversized
/// unstripped debug binaries must fail validation before installation.
pub const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;

/// The metadata size cap is separate because the root validator buffers and
/// parses `meta.json` in memory rather than draining it like target content.
/// Reusing [`MAX_BINARY_BYTES`] would permit a multi-megabyte allocation for a commit
/// and summary that should be small.
pub const MAX_META_BYTES: u64 = 16 * 1024;

/// The total input cap is independent of per-entry caps: many small `pwa/`
/// files can exceed a total limit without any file exceeding its own cap.
///
/// The tar library buffers GNU long-name, long-link and PAX extension records
/// before exposing entry paths or sizes. Those allocations cannot be capped
/// by entry validation, but their input passes through [`HashingReader`] and
/// is subject to this limit.
pub const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;

/// Each server binary requires one entry at its exact path, containing the
/// entire replacement.
pub const PREFIX_TUNNELD: &str = "bin/tunneld";
/// See [`PREFIX_TUNNELD`].
pub const PREFIX_TUNEL_CP: &str = "bin/tunel-cp";
/// See [`PREFIX_TUNNELD`].
pub const PREFIX_TUNEL_RESIDENT: &str = "bin/tunel-resident";
/// Each static asset from `npm run build` occupies a separate entry under
/// this prefix, while the manifest reports one PWA target.
pub const PREFIX_PWA: &str = "pwa/";

/// Manifest targets follow this fixed order, independent of tar entry order.
/// Binary paths match exactly, while the PWA path is a prefix.
pub const ALLOWED_PREFIXES: [&str; 4] = [
    PREFIX_TUNNELD,
    PREFIX_TUNEL_CP,
    PREFIX_TUNEL_RESIDENT,
    PREFIX_PWA,
];

/// Read build claims from this optional entry, without installing it.
const META_JSON: &str = "meta.json";

/// The hash covers the raw stream read by [`validate_bundle`], rather than
/// a separate copy or a hash claimed by the bundle.
///
/// The `claimed_commit` and `claimed_summary` fields contain unverified
/// stager-supplied `meta.json` values, as in [`proto::update::DeployCard`].
/// Callers must label them as claims when displaying them.
///
/// Fields stay private because deploy signatures bind to `sha256`. Other
/// modules must not construct or alter a manifest with an arbitrary hash
/// that appears to have been validated. Only this module constructs manifests,
/// and [`validate_bundle`] sets the final hash before returning one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleManifest {
    sha256: String,
    targets: Vec<DeployTarget>,
    claimed_commit: Option<String>,
    claimed_summary: Option<String>,
}

impl BundleManifest {
    /// Return the stream's hex-encoded SHA-256 without permitting modification.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Targets follow [`ALLOWED_PREFIXES`] order. Byte counts measure drained
    /// content rather than declared sizes.
    pub fn targets(&self) -> &[DeployTarget] {
        &self.targets
    }

    /// The stager's commit claim is unverified.
    pub fn claimed_commit(&self) -> Option<&str> {
        self.claimed_commit.as_deref()
    }

    /// The stager's summary claim is unverified.
    pub fn claimed_summary(&self) -> Option<&str> {
        self.claimed_summary.as_deref()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// Reading or tar parsing failed. The validator converts I/O errors
    /// caused by [`MAX_BUNDLE_BYTES`] into [`BundleError::BundleTooLarge`].
    #[error("could not read the bundle: {0}")]
    Io(#[from] io::Error),
    /// The validator rejects non-normal path components, including absolute
    /// roots and `..`.
    /// A text prefix check alone would admit `bin/tunneld/../../etc/shadow`.
    #[error("bundle entry escapes its own path: {0}")]
    PathEscape(String),
    /// Distinguish symlinks because an allowed path could point outside the
    /// layout to any file reachable by the root installer.
    #[error("bundle entry is a symlink: {0}")]
    Symlink(String),
    /// The validator rejects directories, hard links, device nodes and other
    /// non-regular types.
    #[error("bundle entry is not a regular file: {0}")]
    NotRegularFile(String),
    /// Binary paths must match exactly. Other paths must be under `pwa/` or
    /// equal `meta.json`.
    #[error("bundle entry is outside the allowed layout: {0}")]
    OutsideAllowlist(String),
    /// Enforce [`MAX_BINARY_BYTES`] for targets and [`MAX_META_BYTES`] for
    /// metadata using bytes read, rather than trusting declared sizes.
    #[error("bundle entry exceeds its size cap: {0}")]
    EntryTooLarge(String),
    /// The bundle size cap counts all input bytes, including metadata and padding.
    #[error("bundle exceeds the maximum bundle size")]
    BundleTooLarge,
    /// Metadata must deserialize as `MetaJson`.
    #[error("meta.json is not valid: {0}")]
    InvalidMeta(String),
    /// The validator rejects nonzero bytes after the tar end marker. An
    /// appended archive would otherwise be included in the signed hash while
    /// its entries were absent from the manifest.
    #[error("bundle carries data after the end-of-archive marker")]
    TrailingData,
    /// The trailing drain found less than a full zero block. This detects
    /// block-aligned truncation that produces no tar I/O error. A partial
    /// block may instead fail earlier as [`BundleError::Io`]. The parser's
    /// end-of-entries result alone cannot establish a complete end marker.
    #[error("bundle ends before a complete end-of-archive marker")]
    Truncated,
    /// The validator rejects repeated canonical paths, including `meta.json`.
    /// Duplicate binaries would report a summed size that no installed file
    /// has, and duplicate PWA paths would silently overwrite earlier entries.
    #[error("bundle carries the same path more than once: {0}")]
    DuplicateEntry(String),
    /// The validator rejects empty and metadata-only bundles so approval always
    /// installs at least one target rather than presenting an unexplained no-op.
    #[error("bundle carries no targets")]
    EmptyBundle,
}

/// Missing fields or absent metadata produce `None` in [`BundleManifest`],
/// keeping absent claims distinct from empty strings.
#[derive(Debug, Deserialize)]
struct MetaJson {
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

/// Validate and hash one tar stream in the same pass.
///
/// Require regular files, relative normal path components, unique paths
/// within the fixed layout and at least one target. Bound target entries by
/// [`MAX_BINARY_BYTES`], metadata by [`MAX_META_BYTES`] and all input by
/// [`MAX_BUNDLE_BYTES`]. Check actual bytes read, including a complete end
/// marker even when truncation occurs at a block boundary. Metadata must
/// deserialize as `MetaJson`, but its claims are not verified.
///
/// The returned hash includes end markers and padding, matching an independent
/// digest of the entire input. Drain bytes left by the parser before finalizing
/// the hash, rejecting nonzero trailing data and incomplete termination through
/// [`drain_trailing_zeros`].
pub fn validate_bundle<R: Read>(reader: R) -> Result<BundleManifest, BundleError> {
    let mut hashing = HashingReader::new(reader);
    let parsed = parse_entries(&mut hashing);

    // Tar wraps cap failures as ordinary I/O errors. Check the reader's flag
    // rather than the error text to report `BundleTooLarge` consistently.
    if hashing.exceeded {
        return Err(BundleError::BundleTooLarge);
    }
    let mut manifest = parsed?;

    // Include the unread end marker and padding in the hash. Require zeros
    // so an appended archive cannot be signed while absent from the manifest.
    // Require another full block because tar treats block-aligned EOF like
    // its first zero terminator block. See `drain_trailing_zeros`.
    let drained = drain_trailing_zeros(&mut hashing);
    if hashing.exceeded {
        return Err(BundleError::BundleTooLarge);
    }
    drained?;

    manifest.sha256 = hashing.into_digest_hex();
    Ok(manifest)
}

/// Tar headers and terminator blocks have this fixed format size. Entry
/// content is padded to this alignment. The tar crate's constant is private,
/// so use the format's value without depending on library internals.
const TAR_BLOCK_BYTES: u64 = 512;

/// Drain the remainder through [`HashingReader`] before deciding whether it
/// contains nonzero trailing data or lacks a full zero block. The drain must
/// consume and hash every remaining byte even when nonzero data or truncation
/// makes validation fail. A read error or the stream cap can stop the drain early.
///
/// Tar termination requires two zero blocks, but the parser consumes only
/// the first. Its `try_read_all` reports end-of-entries identically for that
/// block and for EOF with no bytes read. Thus a block-aligned cut after entry
/// content, with zero or one terminator blocks, can complete the entry loop
/// without an I/O error. A complete archive leaves at least the second zero
/// block unread. Requiring [`TAR_BLOCK_BYTES`] here distinguishes those cuts
/// from a complete archive.
fn drain_trailing_zeros<R: Read>(reader: &mut R) -> Result<(), BundleError> {
    let mut buf = [0u8; 8192];
    let mut saw_nonzero = false;
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if !saw_nonzero && buf[..n].iter().any(|&b| b != 0) {
            saw_nonzero = true;
        }
    }
    if saw_nonzero {
        return Err(BundleError::TrailingData);
    }
    if total < TAR_BLOCK_BYTES {
        return Err(BundleError::Truncated);
    }
    Ok(())
}

/// Entry parsing is separate so [`validate_bundle`] checks the cap flag after
/// both parsing and the trailing drain.
fn parse_entries<R: Read>(reader: &mut R) -> Result<BundleManifest, BundleError> {
    let mut archive = tar::Archive::new(reader);
    let mut target_bytes: [Option<u64>; ALLOWED_PREFIXES.len()] = [None; ALLOWED_PREFIXES.len()];
    let mut claimed_commit = None;
    let mut claimed_summary = None;
    // Include metadata in duplicate checks so no later entry overrides a claim.
    let mut seen_paths: HashSet<String> = HashSet::new();

    for entry in archive.entries()? {
        let mut entry = entry?;
        let header = entry.header();
        let entry_type = header.entry_type();
        let raw_path = entry.path()?.into_owned();
        let display = raw_path.display().to_string();

        match entry_type {
            tar::EntryType::Regular => {}
            tar::EntryType::Symlink => return Err(BundleError::Symlink(display)),
            _ => return Err(BundleError::NotRegularFile(display)),
        }

        check_relative_path(&raw_path, &display)?;

        let canon = canonical_str(&raw_path)
            .ok_or_else(|| BundleError::OutsideAllowlist(display.clone()))?;

        if !seen_paths.insert(canon.clone()) {
            return Err(BundleError::DuplicateEntry(display));
        }

        if canon == META_JSON {
            // Cap metadata during the read, before allocating its entire
            // content for JSON parsing. Target content is only drained.
            let mut buf = Vec::new();
            read_capped(&mut entry, &mut buf, MAX_META_BYTES)
                .map_err(|_| BundleError::EntryTooLarge(display.clone()))?;
            let meta: MetaJson = serde_json::from_slice(&buf)
                .map_err(|e| BundleError::InvalidMeta(e.to_string()))?;
            claimed_commit = meta.commit;
            claimed_summary = meta.summary;
            continue;
        }

        let slot = classify_target(&canon)
            .ok_or_else(|| BundleError::OutsideAllowlist(display.clone()))?;

        // Count drained bytes for the cap and the displayed `DeployTarget.bytes`.
        // Both ustar size and PAX-resolved `entry.size()` are input claims.
        // The tar library lets a preceding PAX `size` override the ustar field,
        // so parser disagreement can make declared sizes differ. Measuring
        // the drain avoids reporting or bounding content by either claim alone.
        let copied = io::copy(&mut entry, &mut io::sink())?;
        if copied > MAX_BINARY_BYTES {
            return Err(BundleError::EntryTooLarge(display));
        }

        target_bytes[slot] = Some(target_bytes[slot].unwrap_or(0) + copied);
    }

    let mut targets = Vec::new();
    for (slot, name) in ALLOWED_PREFIXES.iter().enumerate() {
        if let Some(bytes) = target_bytes[slot] {
            targets.push(DeployTarget {
                name: (*name).to_string(),
                bytes,
            });
        }
    }

    // Empty or metadata-only archives must not produce a deploy approval
    // that installs nothing without explaining that to the operator.
    if targets.is_empty() {
        return Err(BundleError::EmptyBundle);
    }

    Ok(BundleManifest {
        sha256: String::new(),
        targets,
        claimed_commit,
        claimed_summary,
    })
}

/// Read at most `cap + 1` bytes into an initially empty buffer. The extra byte
/// distinguishes content exactly at the cap from oversized content without
/// allocating for the entire entry before checking its size.
fn read_capped<R: Read>(reader: &mut R, buf: &mut Vec<u8>, cap: u64) -> io::Result<()> {
    let mut limited = reader.take(cap + 1);
    limited.read_to_end(buf)?;
    if buf.len() as u64 > cap {
        return Err(io::Error::other("entry exceeds its cap"));
    }
    Ok(())
}

/// The path check requires nonempty paths whose parsed components are all
/// normal. Inspect components to reject roots and `..` even after an allowed
/// text prefix.
/// The path iterator normalizes repeated separators and interior `.` segments.
fn check_relative_path(path: &Path, display: &str) -> Result<(), BundleError> {
    if path.as_os_str().is_empty() {
        return Err(BundleError::PathEscape(display.to_string()));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => return Err(BundleError::PathEscape(display.to_string())),
        }
    }
    Ok(())
}

/// Join previously validated normal components with `/`. Non-UTF-8 components
/// return `None` and are rejected as outside the string-based allowlist.
fn canonical_str(path: &Path) -> Option<String> {
    let mut out = String::new();
    for component in path.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(part.to_str()?);
    }
    Some(out)
}

fn classify_target(canon: &str) -> Option<usize> {
    if canon == PREFIX_TUNNELD {
        return Some(0);
    }
    if canon == PREFIX_TUNEL_CP {
        return Some(1);
    }
    if canon == PREFIX_TUNEL_RESIDENT {
        return Some(2);
    }
    if let Some(rest) = canon.strip_prefix(PREFIX_PWA) {
        if !rest.is_empty() {
            return Some(3);
        }
    }
    None
}

/// Hash and cap the same reads so oversized streams cannot be read or hashed
/// to completion, including tar metadata consumed before entry validation.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
    total: u64,
    exceeded: bool,
}

impl<R: Read> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            total: 0,
            exceeded: false,
        }
    }

    fn into_digest_hex(self) -> String {
        hex::encode(self.hasher.finalize())
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.total = self.total.saturating_add(n as u64);
            if self.total > MAX_BUNDLE_BYTES {
                self.exceeded = true;
                return Err(io::Error::other("bundle exceeds the maximum bundle size"));
            }
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}

//! The closed bundle format a staged build must hold.
//!
//! A bundle is a tar stream — no compression, so nothing here decompresses
//! attacker-controlled input before looking at it — read by exactly one
//! interpreter, [`validate_bundle`]. Everything else in this daemon that
//! looks at a staged build sees the [`BundleManifest`] this function
//! produces, never the tar bytes directly.
//!
//! The format is closed by construction rather than by a later check: only
//! four path prefixes are recognised as something a bundle may carry, plus
//! one fixed metadata file. A tar entry may be a regular file at one of
//! those paths, or it is refused outright — no directory entry, no symlink,
//! no hard link, no device node, and nothing else at any other path. In
//! particular there is no way to spell an entry that runs at install time or
//! that changes what the installed binaries read as configuration: a bundle
//! carries binaries and static assets, never a script and never a config
//! file, and the allowlist below is what makes that impossible to represent
//! rather than merely rejected on inspection. Running this parser as root
//! against a stream nobody has yet vouched for is itself the reason the
//! format has no features beyond what a fixed, closed layout needs — every
//! byte a general-purpose archive format can carry (extended attributes,
//! sparse files, arbitrary link targets, run-length metadata) is a byte this
//! parser does not have to reason about the safety of, because it is not on
//! the allowlist.
//!
//! [`validate_bundle`] hashes the raw bytes of the stream as it reads them,
//! so the returned [`BundleManifest::sha256`] is computed once, over exactly
//! the bytes a caller handed in — never recomputed later from a copy that
//! might have changed underneath.

use std::collections::HashSet;
use std::io::{self, Read};
use std::path::{Component, Path};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use proto::update::DeployTarget;

/// A whole Rust binary is comfortably under this; the raised ceiling exists
/// so a debug build (unstripped, with symbols) staged by mistake fails
/// loudly as "too large" rather than passing through and only mattering once
/// installed.
pub const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;

/// `meta.json` is a document parsed in this (root) process's own address
/// space, not a file written to disk — a different thing to bound than
/// [`MAX_BINARY_BYTES`], which is about what ends up on disk as an installed
/// target. Kept as its own constant rather than reusing `MAX_BINARY_BYTES`
/// or being folded into it: a ceiling sized for "a whole binary" and a
/// ceiling sized for "a one-line commit and summary" measure different
/// things, and reconciling them would let a multi-megabyte `meta.json` be
/// read to completion here on the strength of a cap meant for something
/// else entirely.
pub const MAX_META_BYTES: u64 = 16 * 1024;

/// The whole bundle: three binaries plus a PWA asset tree, each already
/// bounded individually by [`MAX_BINARY_BYTES`]. Bounded independently of
/// that per-entry cap because a bundle carrying many small `pwa/` files could
/// otherwise sum to an unbounded total while no single entry ever tripped the
/// per-entry check.
///
/// This is also the real memory bound on parsing a bundle at all, not just
/// the bound on its declared content. `tar-rs` buffers GNU long-name/
/// long-link extension entries and PAX extension records internally before
/// it ever hands this module a path or a size — buffering this module has no
/// hook into and cannot cap on its own terms. Every byte of that buffering
/// still passes through [`HashingReader`] on its way in, so it is bounded by
/// this constant along with everything else in the stream.
pub const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;

/// A whole binary, staged at exactly this path, is the only shape one of the
/// three server binaries may take in a bundle — one tar entry, the entire
/// replacement.
pub const PREFIX_TUNNELD: &str = "bin/tunneld";
/// See [`PREFIX_TUNNELD`].
pub const PREFIX_TUNEL_CP: &str = "bin/tunel-cp";
/// See [`PREFIX_TUNNELD`].
pub const PREFIX_TUNEL_RESIDENT: &str = "bin/tunel-resident";
/// A directory prefix, not a single file: the PWA target is however many
/// static assets `npm run build` produced, each carried as its own entry
/// under this prefix.
pub const PREFIX_PWA: &str = "pwa/";

/// The four allowed path prefixes, in the fixed order [`BundleManifest`]'s
/// `targets` are reported in — independent of the order entries happen to
/// appear in the tar stream, so two bundles carrying the same targets report
/// them identically regardless of how they were built.
pub const ALLOWED_PREFIXES: [&str; 4] = [
    PREFIX_TUNNELD,
    PREFIX_TUNEL_CP,
    PREFIX_TUNEL_RESIDENT,
    PREFIX_PWA,
];

/// The one metadata entry a bundle may carry outside the four target
/// prefixes: not a target, never installed, read only for the claims it
/// carries about the build.
const META_JSON: &str = "meta.json";

/// What a validated bundle contains.
///
/// `sha256` is computed by [`validate_bundle`] over the raw bytes of the
/// stream it was handed, as it read them — never over a copy taken before or
/// after, and never trusted from the bundle itself, which carries no claim
/// about its own hash.
///
/// `claimed_commit` and `claimed_summary` come from the bundle's
/// `meta.json`, when present. They are named `claimed_*` for the reason
/// [`proto::update::DeployCard`]'s fields of the same name are: whoever
/// staged the build wrote them, nothing here checks them against anything,
/// and a caller that displays them without saying so is presenting a claim
/// as a fact the parse verified.
///
/// Fields are private with read-only accessors below rather than public,
/// deliberately: `sha256` is the value an operator's tap signature binds to.
/// A struct with public fields can be hand-built by any later module with
/// any `sha256` it likes, indistinguishable from one this parser actually
/// produced — the whole point of computing the hash *here*, over bytes this
/// module itself read, is lost the moment something downstream can also
/// mint one. Keeping the fields private inside this module means
/// [`validate_bundle`] is the only place in the crate that can construct a
/// [`BundleManifest`] at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleManifest {
    sha256: String,
    targets: Vec<DeployTarget>,
    claimed_commit: Option<String>,
    claimed_summary: Option<String>,
}

impl BundleManifest {
    /// The bundle's SHA-256, hex-encoded. See the struct's own doc comment
    /// for why this is read-only.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// What the bundle replaces, in [`ALLOWED_PREFIXES`] order, and how many
    /// bytes of real (drained, not merely declared) content each carried.
    pub fn targets(&self) -> &[DeployTarget] {
        &self.targets
    }

    /// The commit `meta.json` claimed, if it claimed one. See the struct's
    /// own doc comment: a claim, not a fact this parse verified.
    pub fn claimed_commit(&self) -> Option<&str> {
        self.claimed_commit.as_deref()
    }

    /// The summary `meta.json` claimed, if it claimed one. Same caveat as
    /// [`Self::claimed_commit`].
    pub fn claimed_summary(&self) -> Option<&str> {
        self.claimed_summary.as_deref()
    }
}

/// Why a bundle was refused, or why it could not be read at all.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The stream ended, or the underlying reader failed, before a valid tar
    /// stream could be parsed. Also covers a read that failed because the
    /// bundle exceeded [`MAX_BUNDLE_BYTES`] partway through an entry's
    /// content, where the failure surfaces from inside the tar parser's own
    /// I/O rather than at the point this module could name it directly — see
    /// [`BundleError::BundleTooLarge`], which is what a caller reading the
    /// size cap should match on instead of this variant when the cap was the
    /// cause.
    #[error("could not read the bundle: {0}")]
    Io(#[from] io::Error),
    /// An entry's path is absolute, contains a `..` component, or is
    /// otherwise not a plain sequence of ordinary names. Checked by walking
    /// every component of the path rather than by testing whether the path's
    /// text merely starts with an allowed prefix — a component walk is what
    /// tells `bin/tunneld` apart from `bin/tunneld/../../etc/shadow`, which
    /// begins with the same characters.
    #[error("bundle entry escapes its own path: {0}")]
    PathEscape(String),
    /// An entry is a symlink. Refused by its own variant, distinct from
    /// [`BundleError::NotRegularFile`], because a symlink is the one
    /// non-regular entry kind that would otherwise still look like it names
    /// a file inside the allowlist while actually pointing anywhere the
    /// installer's own privileges can reach.
    #[error("bundle entry is a symlink: {0}")]
    Symlink(String),
    /// An entry is a directory, hard link, device node, or anything else
    /// that is not a plain regular file.
    #[error("bundle entry is not a regular file: {0}")]
    NotRegularFile(String),
    /// An entry's path does not begin with one of [`ALLOWED_PREFIXES`] and is
    /// not `meta.json`.
    #[error("bundle entry is outside the allowed layout: {0}")]
    OutsideAllowlist(String),
    /// A target entry's actual content exceeds [`MAX_BINARY_BYTES`], or
    /// `meta.json`'s exceeds [`MAX_META_BYTES`]. Measured from bytes
    /// actually read, never from a declared size — see the comment at the
    /// `io::copy` call in `parse_entries` for why a declared size is not
    /// trusted for this check.
    #[error("bundle entry exceeds its size cap: {0}")]
    EntryTooLarge(String),
    /// The bundle stream as a whole exceeds [`MAX_BUNDLE_BYTES`].
    #[error("bundle exceeds the maximum bundle size")]
    BundleTooLarge,
    /// `meta.json` is present but is not the JSON object this module
    /// expects.
    #[error("meta.json is not valid: {0}")]
    InvalidMeta(String),
    /// A non-zero byte was found after the tar parser's own end-of-archive
    /// marker. Refused rather than silently hashed past: an archive format
    /// with no length prefix has no other way to say "there is more here
    /// than the entries you just parsed describe," and a second archive
    /// appended after the first would otherwise validate as if it were
    /// never there — the manifest describes only what the entry loop saw,
    /// but the signature this manifest's hash eventually sits under would
    /// cover the appended bytes too.
    #[error("bundle carries data after the end-of-archive marker")]
    TrailingData,
    /// The stream ended before a genuine end-of-archive marker was ever
    /// read — whether that happened cleanly at a tar block boundary (no
    /// I/O error at all, the shape this variant exists for) or was already
    /// caught as an ordinary read failure partway through a block. A bundle
    /// that stops here is not a smaller, complete bundle: it is a cut one,
    /// and this crate never treats those as the same thing. See the
    /// comment on [`drain_trailing_zeros`] for why the tar parser's own
    /// notion of "no more entries" cannot be trusted to mean "the stream
    /// was not cut short."
    #[error("bundle ends before a complete end-of-archive marker")]
    Truncated,
    /// The same canonical path — a target or `meta.json` — appeared more
    /// than once. A single-file target (one of the three binaries) counted
    /// twice would report a summed size no installed file will ever have;
    /// two entries at the same `pwa/` path would silently let the second
    /// overwrite the first at install time with no record that happened.
    #[error("bundle carries the same path more than once: {0}")]
    DuplicateEntry(String),
    /// The bundle validated but named no target at all — every entry was
    /// `meta.json`, or the archive was empty. A card built from this
    /// manifest would ask the operator to approve a deploy that installs
    /// nothing, with no indication that is what they were agreeing to.
    #[error("bundle carries no targets")]
    EmptyBundle,
}

/// The claims `meta.json` may carry. Both optional: a bundle that omits
/// either, or omits the file entirely, is not a smaller claim, it is no
/// claim, and [`BundleManifest`] represents that as `None` rather than as an
/// empty string.
#[derive(Debug, Deserialize)]
struct MetaJson {
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

/// Reads `reader` as a tar stream, hashing the raw bytes as they are read,
/// and returns the [`BundleManifest`] it describes.
///
/// Refuses, in the same pass rather than in a later check: any entry that is
/// not a regular file; any symlink; any entry whose path is absolute, holds a
/// `..` component, or otherwise is not a plain relative name; any entry
/// outside [`ALLOWED_PREFIXES`] and not `meta.json`; a target entry whose
/// actual content exceeds [`MAX_BINARY_BYTES`]; a `meta.json` whose actual
/// content exceeds [`MAX_META_BYTES`]; the same path appearing twice; a
/// bundle naming no target at all; a stream cut short before a genuine
/// end-of-archive marker was read, however block-aligned the cut; and a
/// stream over [`MAX_BUNDLE_BYTES`] in total. `meta.json`, if present, is
/// parsed for its claims; nothing else about its content is checked.
///
/// The returned `sha256` covers every byte this function pulled from
/// `reader`, including whatever the tar parser itself did not consume as
/// entry content — this function drains the stream to its end (refusing any
/// non-zero byte found there as [`BundleError::TrailingData`], and refusing
/// a stream that ran out before a full trailing block as
/// [`BundleError::Truncated`] — see [`drain_trailing_zeros`] for why a
/// short stream cannot be told apart from a complete one any earlier than
/// this) before finishing the hash, so the digest matches one taken
/// independently over the same bytes handed to `reader`.
pub fn validate_bundle<R: Read>(reader: R) -> Result<BundleManifest, BundleError> {
    let mut hashing = HashingReader::new(reader);
    let parsed = parse_entries(&mut hashing);

    // The cap can be what caused `parsed` to be an `Err` — the tar parser
    // surfaces our own read failure as an ordinary I/O error, with no way to
    // tell it apart from a real I/O failure once it has passed through tar's
    // own error wrapping. The flag is checked directly rather than inferred
    // from the error's shape, so a caller sees `BundleTooLarge` regardless of
    // how the parser chose to report the read that tripped it.
    if hashing.exceeded {
        return Err(BundleError::BundleTooLarge);
    }
    let mut manifest = parsed?;

    // Drain whatever the tar parser left unread — end-of-archive markers and
    // block padding are part of the byte stream a caller handed in, and the
    // digest must cover them for it to equal a hash taken independently over
    // the whole stream. Every drained byte must be zero: the tar parser
    // stops at the first all-zero block it reads as the end-of-archive
    // marker, so anything non-zero after that point is not padding, it is
    // data the entry loop above never looked at — most concretely, a second
    // tar archive appended after the first, which would otherwise validate
    // and hash clean while the manifest describes only the first one. And
    // at least one full block of it must be present at all: the tar parser
    // reads "no more bytes anywhere" the same way it reads "found the
    // marker, stop," so a stream cut short at or after the last real entry
    // — including at a block-aligned offset, which is otherwise invisible
    // to ordinary I/O failure — would otherwise pass this same drain as a
    // smaller, complete bundle. See `drain_trailing_zeros` for the full
    // reasoning.
    let drained = drain_trailing_zeros(&mut hashing);
    if hashing.exceeded {
        return Err(BundleError::BundleTooLarge);
    }
    drained?;

    manifest.sha256 = hashing.into_digest_hex();
    Ok(manifest)
}

/// The tar format's fixed block size: every header, and every span of
/// padding or terminator bytes, is a multiple of this many bytes. `tar-rs`
/// has its own copy of this same constant, but keeps it private — this one
/// is a local copy of a fact about the *format*, not about that crate's
/// implementation, so it carries no drift risk against a dependency this
/// module does not otherwise reach into.
const TAR_BLOCK_BYTES: u64 = 512;

/// Reads `reader` to end-of-stream, returning [`BundleError::TrailingData`]
/// on the first non-zero byte found, and [`BundleError::Truncated`] if fewer
/// than one full tar block of zero bytes follows. Reads (and hashes, since
/// `reader` here is always the [`HashingReader`]) every remaining byte
/// regardless of which failure applies — a caller must not stop early at the
/// first violation, because the digest this function's caller finishes
/// afterward has to cover the whole stream whether or not the stream turns
/// out to be valid.
///
/// **Why the length check exists, not just the zero check.** The tar parser
/// stops scanning entries the instant it reads one all-zero 512-byte block,
/// and by then it has already consumed that block from `reader` — a real
/// end-of-archive marker is two such blocks (what every bundle this crate
/// validates is built with), but the parser only asks for, and only
/// consumes, the first before concluding "no more entries." Critically, the
/// parser treats that outcome identically to a stream that has *no bytes
/// left to read at all*: `tar-rs`'s own `try_read_all` returns the same "no
/// more entries" signal for "read a genuine zero block" and for "the read
/// returned nothing, the stream is over." So a stream cut short anywhere at
/// or after the last real entry's own content — whether that cut lands
/// with zero terminator bytes present, or with exactly the first of the two
/// present and the second missing — produces the exact same "entries loop
/// finished cleanly" result a genuinely complete bundle does. The only place
/// that difference is still visible is right here: a complete bundle always
/// has one more full zero block left in `reader` after the entries loop
/// returns (the second of the standard pair, since the parser only consumed
/// the first); a truncated one has less than that, however small. Requiring
/// at least [`TAR_BLOCK_BYTES`] of trailing zero content — not merely "zero
/// or more" — is what turns "ran out of stream" back into a hard error
/// instead of a quietly smaller, complete-looking bundle.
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

/// The per-entry parse loop, factored out of [`validate_bundle`] so that
/// function alone owns the two-stage exceeded-flag check around it.
fn parse_entries<R: Read>(reader: &mut R) -> Result<BundleManifest, BundleError> {
    let mut archive = tar::Archive::new(reader);
    let mut target_bytes: [Option<u64>; ALLOWED_PREFIXES.len()] = [None; ALLOWED_PREFIXES.len()];
    let mut claimed_commit = None;
    let mut claimed_summary = None;
    // Every canonical path seen so far, targets and `meta.json` alike. A
    // path repeating is refused outright rather than merged or
    // last-write-wins: see `BundleError::DuplicateEntry`.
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
            // `meta.json`'s content is kept in memory (it is parsed as
            // JSON, unlike a target's content, which is only ever drained
            // to a sink) — so its cap has to be enforced *while* reading,
            // not after, or an oversized entry would already be sitting in
            // this process's memory by the time its length was checked.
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

        // The declared size — whether read from the raw ustar header field
        // or from tar-rs's own pax-resolved `entry.size()` — is a claim
        // carried *inside* the stream, not a fact about it: tar-rs overrides
        // the ustar header's size field with a preceding PAX extension
        // record's `size` key when one precedes the entry, precisely because
        // disagreement among parsers about which field wins is how a
        // malicious archive is built to look different to different
        // readers. Trusting either declared value here would let a bundle's
        // own header lie about how large a target is — both to the per-entry
        // cap, which would then bound nothing, and to `DeployTarget.bytes`,
        // which the operator is shown as a fact about what they are
        // approving. The only number that is actually a fact about this
        // entry's content is how many bytes were actually read while
        // draining it, which is what `io::copy`'s return value is.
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

    // A bundle naming no target at all — every entry was `meta.json`, or
    // there were no entries — would still validate and hash clean, and a
    // card built from it could be approved by a tap that installs nothing
    // and is told nothing different from any other card.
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

/// Reads all of `reader` into `buf`, refusing with an error if more than
/// `cap` bytes arrive. Bounded with [`Read::take`] rather than read fully
/// and checked afterward, so the amount ever held in memory is capped at
/// `cap + 1` bytes regardless of how large the real entry is — the "+1" is
/// what lets this function tell "exactly `cap` bytes, and then EOF" apart
/// from "at least `cap + 1` bytes, more than allowed."
fn read_capped<R: Read>(reader: &mut R, buf: &mut Vec<u8>, cap: u64) -> io::Result<()> {
    let mut limited = reader.take(cap + 1);
    limited.read_to_end(buf)?;
    if buf.len() as u64 > cap {
        return Err(io::Error::other("entry exceeds its cap"));
    }
    Ok(())
}

/// Refuses anything but a plain relative path: no leading `/`, no `.`, no
/// `..`, nothing a `..` could hide inside a longer path. Walked
/// component-by-component rather than tested against the path's text, so
/// that no spelling of an escape — however many `..` segments, wherever they
/// sit — can pass by looking enough like an allowed prefix at a glance.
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

/// Rebuilds `path` as a `/`-joined string of its own components. Called only
/// after [`check_relative_path`] has confirmed every component is
/// [`Component::Normal`], so this is a reformat, not a second validation
/// pass — a component that fails `to_str` (not valid UTF-8) still yields
/// `None` here, which callers read as "outside the allowlist": a name that
/// cannot even be compared against the allowlist's literal strings is not
/// on it.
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

/// Which of [`ALLOWED_PREFIXES`] `canon` names, as an index into it — or
/// `None` if it names none of them.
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

/// A [`Read`] wrapper that hashes every byte pulled through it and fails
/// once the running total exceeds [`MAX_BUNDLE_BYTES`], so a bundle far
/// larger than any legitimate build cannot be read to completion — and
/// cannot be hashed to completion either, since the two happen together on
/// the same pass.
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

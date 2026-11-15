//! Tests for the bundle format: what a hostile or malformed tar stream may
//! and may not smuggle past `validate_bundle`.
//!
//! These build raw tar bytes by hand rather than through `tar::Builder`,
//! deliberately: `tar::Builder`'s own path validation refuses a `..`
//! component before it ever reaches the archive, which is exactly the
//! property `validate_bundle` is supposed to be the one thing checking. A
//! bundle nobody trusts yet is not assumed to have been built by a
//! cooperative tool, so the fixtures here are not either.

use std::io::Cursor;

use sha2::{Digest, Sha256};

use proto::update::DeployTarget;
use tunel_updated::bundle::{validate_bundle, BundleError, MAX_BINARY_BYTES};

// ---------------------------------------------------------- raw tar bytes

fn octal_field(value: u64, width: usize) -> Vec<u8> {
    let digits = width - 1;
    let s = format!("{:0width$o}", value, width = digits);
    let mut out = s.into_bytes();
    out.push(0);
    out
}

/// One 512-byte USTAR header, built field-by-field rather than through the
/// `tar` crate's own writer, so a name this repo's parser must refuse (a
/// `..` component, for instance) can still be placed in it.
fn tar_header(name: &str, size: u64, typeflag: u8, linkname: &str) -> [u8; 512] {
    let mut h = [0u8; 512];

    let name_bytes = name.as_bytes();
    h[0..name_bytes.len()].copy_from_slice(name_bytes);

    h[100..108].copy_from_slice(&octal_field(0o644, 8));
    h[108..116].copy_from_slice(&octal_field(0, 8));
    h[116..124].copy_from_slice(&octal_field(0, 8));
    h[124..136].copy_from_slice(&octal_field(size, 12));
    h[136..148].copy_from_slice(&octal_field(0, 12));

    h[156] = typeflag;

    let link_bytes = linkname.as_bytes();
    h[157..157 + link_bytes.len()].copy_from_slice(link_bytes);

    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");

    h[329..337].copy_from_slice(&octal_field(0, 8));
    h[337..345].copy_from_slice(&octal_field(0, 8));

    // POSIX: the checksum is computed with the checksum field itself held as
    // eight spaces, then written back over that field.
    for b in &mut h[148..156] {
        *b = b' ';
    }
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    let chksum = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(chksum.as_bytes());

    h
}

fn tar_regular(name: &str, content: &[u8]) -> Vec<u8> {
    let mut out = tar_header(name, content.len() as u64, b'0', "").to_vec();
    out.extend_from_slice(content);
    let pad = (512 - (content.len() % 512)) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

fn tar_symlink(name: &str, target: &str) -> Vec<u8> {
    tar_header(name, 0, b'2', target).to_vec()
}

fn tar_directory(name: &str) -> Vec<u8> {
    tar_header(name, 0, b'5', "").to_vec()
}

/// Just the entries, concatenated — no end-of-archive marker at all. Broken
/// out from [`tar_archive`] so a caller can compute exact, non-magic byte
/// offsets for truncating a real archive at a specific point relative to its
/// own entries, rather than guessing at a fixed number.
fn tar_entries_only(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        out.extend_from_slice(entry);
    }
    out
}

fn tar_archive(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out = tar_entries_only(entries);
    // Two all-zero 512-byte blocks mark the end of the archive.
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

/// Bytes appended after the end-of-archive marker, for exercising
/// `BundleError::TrailingData`. `tar_archive` always terminates with 1024
/// zero bytes; this helper builds an archive that carries `extra` after
/// that point instead of stopping there.
fn tar_archive_with_trailing(entries: &[Vec<u8>], extra: &[u8]) -> Vec<u8> {
    let mut out = tar_archive(entries);
    out.extend_from_slice(extra);
    out
}

/// One PAX extended-header record: `"<len> <key>=<value>\n"`, where `len` is
/// the decimal length of the whole record including its own digits — a
/// self-referential length computed by iterating to a fixed point, since the
/// digit count of `len` can itself change the record's length.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let suffix = format!(" {key}={value}\n");
    let mut len = suffix.len() + 1;
    loop {
        let candidate = format!("{len}{suffix}");
        if candidate.len() == len {
            return candidate.into_bytes();
        }
        len = candidate.len();
    }
}

/// A PAX local-extension entry (typeflag `x`) carrying `records`. Per the
/// POSIX PAX format, this precedes the real file entry it describes and is
/// consumed by the tar parser as metadata for the *next* entry, never
/// surfaced as an entry of its own.
fn tar_pax_header(records: &[(&str, &str)]) -> Vec<u8> {
    let mut content = Vec::new();
    for (key, value) in records {
        content.extend(pax_record(key, value));
    }
    let mut out = tar_header("pax-extension", content.len() as u64, b'x', "").to_vec();
    out.extend_from_slice(&content);
    let pad = (512 - (content.len() % 512)) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

/// A regular-file entry whose ustar header declares `declared_header_size`
/// (which may be wrong) but which is physically followed by `content` —
/// exactly the shape a PAX `size` override (or any other size lie) needs the
/// declared header field and the real bytes present to be independent of
/// each other.
fn tar_regular_with_declared_size(
    name: &str,
    declared_header_size: u64,
    content: &[u8],
) -> Vec<u8> {
    let mut out = tar_header(name, declared_header_size, b'0', "").to_vec();
    out.extend_from_slice(content);
    let pad = (512 - (content.len() % 512)) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

// -------------------------------------------------------------- fixtures

/// The entries a well-formed test bundle carries, shared by
/// [`valid_bundle_bytes`] and the truncation tests below — the latter need
/// the exact same entry set so they can compute cut points relative to it
/// rather than duplicating the fixture and risking the two drifting apart.
fn valid_bundle_entries() -> Vec<Vec<u8>> {
    let meta = br#"{"commit":"abc123","summary":"a build"}"#;
    vec![
        tar_regular("bin/tunneld", b"tunneld-binary-bytes"),
        tar_regular("bin/tunel-cp", b"tunel-cp-binary-bytes"),
        tar_regular("bin/tunel-resident", b"tunel-resident-binary-bytes"),
        tar_regular("pwa/app.js", b"console.log(1);"),
        tar_regular("pwa/sub/dir/asset.css", b"body{}"),
        tar_regular("meta.json", meta),
    ]
}

fn valid_bundle_bytes() -> Vec<u8> {
    tar_archive(&valid_bundle_entries())
}

// ------------------------------------------------------------------ tests

#[test]
fn escape_path_is_refused() {
    // `pwa/../../etc/passwd` is deliberately not `../escape`: its first
    // component is `pwa`, so it is the one shape of escape that would slip
    // past a naive "does the path's text start with an allowed prefix"
    // check — the kind of check a future refactor of `classify_target`
    // might reach for instead of the component-based one this module uses.
    // `../escape` doesn't test that: it starts under no prefix at all, so
    // the allowlist refuses it whether or not the component walk runs (see
    // the mutation note below — that fixture is refused twice over).
    let archive = tar_archive(&[
        tar_regular("bin/tunneld", b"tunneld-binary-bytes"),
        tar_regular("pwa/../../etc/passwd", b"whatever"),
    ]);

    let result = validate_bundle(Cursor::new(archive));
    // The property that must hold regardless of which layer catches it: an
    // entry naming a path outside the bundle's own tree is never accepted.
    assert!(result.is_err(), "expected refusal, got {result:?}");
    // The specific answer this module gives today.
    assert!(
        matches!(result, Err(BundleError::PathEscape(_))),
        "expected PathEscape, got {result:?}"
    );
}
// Mutation: in `check_relative_path`, change the component match so any
// component other than `Component::Normal` is silently accepted (drop the
// walk's refusal arm) — i.e. make the function always return `Ok(())`. Run:
// `canonical_str` (crates/tunel-updated/src/bundle.rs) still walks
// `path.components()` and independently refuses (returns `None` on) the
// first non-`Normal` component it sees, so this specific mutation is still
// caught — the error becomes `OutsideAllowlist` rather than `PathEscape`,
// and `result.is_err()` still holds. That second, redundant check is exactly
// why `../escape` (the original fixture) could never demonstrate a real
// bypass under this mutation: two independent layers reject a
// non-`Normal` component, so removing one still leaves the general
// `assert!(result.is_err())` above true. This fixture's value is against a
// *different, more realistic* regression this test does not by itself
// prove immune to: `classify_target` or `canonical_str` being rewritten to
// compare against the *raw, unwalked* path text (e.g. `display.starts_with
// ("pwa/")`) instead of the normalized component sequence — a change this
// module's tests do not currently mutate for directly, since it would touch
// two functions' worth of logic at once. What this test does verify today
// is that the actual, shipped combination of `check_relative_path` and
// `canonical_str` refuses this exact adversarial path, and it was run
// against the `check_relative_path`-only mutation above and confirmed to
// still fail (in the `Err` sense the test expects) rather than passing
// silently.

#[test]
fn symlink_entry_is_refused() {
    let archive = tar_archive(&[tar_symlink("bin/tunneld", "/etc/shadow")]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::Symlink(_))),
        "expected Symlink, got {result:?}"
    );
}
// Mutation: in `parse_entries`, remove the `tar::EntryType::Symlink =>
// return Err(BundleError::Symlink(display))` arm so a symlink falls into the
// generic `_ => NotRegularFile` arm instead. Run: the assertion above (which
// matches specifically on `BundleError::Symlink`) then fails because the
// error becomes `NotRegularFile`. Reverted after confirming the failure.

#[test]
fn valid_bundle_sha256_matches_independent_hash() {
    let bytes = valid_bundle_bytes();
    let want = hex::encode(Sha256::digest(&bytes));

    let manifest = validate_bundle(Cursor::new(bytes)).expect("valid bundle parses");
    assert_eq!(manifest.sha256(), want);
}
// Mutation: in `validate_bundle`, delete the `drain_trailing_zeros(&mut
// hashing)` call that runs after `parse_entries` returns (and finish the
// digest without it). The digest is then taken only over the bytes the tar
// parser itself chose to read as entry content and headers, not over the
// trailing end-of-archive zero blocks — so it diverges from a hash computed
// independently over the whole byte stream. Run: this test failed with a
// mismatched hex string, then the drain step was restored. (A different
// mutation on the same call site — keeping the drain but skipping its
// zero-byte check — is what `trailing_data_after_end_of_archive_is_refused`
// exists to catch; that one leaves this test passing, since the digest is
// still correct even when the drained bytes are never inspected.)

/// Neither root component can ship itself.
///
/// `tunel-updated` installs software as root; `tunel-wg-helper` reconfigures
/// the network as root. A bundle that could carry either would let a bad
/// build replace the very thing that is supposed to be able to refuse it, and
/// a bad updater that installed itself could not be undone by another deploy.
/// Both are therefore installed by hand at the keyboard and are absent from
/// the allowlist — which is a property of `ALLOWED_PREFIXES`, and properties
/// stated only in prose are the ones that quietly stop being true.
#[test]
fn neither_root_component_can_be_carried_by_a_bundle() {
    for smuggled in ["bin/tunel-updated", "bin/tunel-wg-helper"] {
        let archive = tar_archive(&[tar_regular(smuggled, b"\x7fELF not really")]);
        let result = validate_bundle(Cursor::new(archive));
        assert!(
            matches!(result, Err(BundleError::OutsideAllowlist(_))),
            "a bundle carrying {smuggled} was not refused: {result:?}"
        );
    }
}
// Mutation: add `"bin/tunel-wg-helper"` to `ALLOWED_PREFIXES` and give it a
// slot in `classify_target`. Run: this test fails on the second name while
// every other test in this file still passes.

#[test]
fn path_outside_allowlist_is_refused() {
    // Not one of the four prefixes, and not `meta.json` either: exactly the
    // shape a smuggled config file would take.
    let archive = tar_archive(&[tar_regular("etc/tunel-updated.toml", b"listen = true")]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::OutsideAllowlist(_))),
        "expected OutsideAllowlist, got {result:?}"
    );
}
// Mutation: in `classify_target`, add a catch-all arm that returns
// `Some(3)` (the `pwa/` slot) for any path that doesn't match one of the
// named prefixes, instead of `None`. Run: `etc/tunel-updated.toml` is then
// silently accepted as if it were a `pwa/` asset and the manifest carries no
// error — this test's `matches!` then fails because `result` is `Ok`.
// Reverted after confirming the failure.

#[test]
fn directory_entry_is_refused() {
    let archive = tar_archive(&[tar_directory("pwa/")]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::NotRegularFile(_))),
        "expected NotRegularFile, got {result:?}"
    );
}
// Mutation: change the entry-type match in `parse_entries` from matching
// only `tar::EntryType::Regular` as the accepted case to also accepting
// `tar::EntryType::Directory` (add a `| tar::EntryType::Directory` to the
// first arm). Run: the directory entry (named `pwa/`, with no trailing
// component) is then accepted by the type check, but its canonical path is
// `pwa` — one component short of matching the `pwa/` prefix, which requires
// something after the slash — so it is refused as `OutsideAllowlist` rather
// than `NotRegularFile`. Either way `result` is not what the assertion
// expects, so this test's `matches!` fails on the wrong error variant.
// Reverted after confirming the failure.

#[test]
fn entry_over_binary_cap_is_refused() {
    // Real content, actually present — not a header that merely declares an
    // oversized length with nothing behind it. A declared-only fixture can
    // only ever fail (deleting the cap check would just surface as a
    // truncated-stream I/O error instead), so it can't tell "the cap
    // refused this" apart from "the archive was malformed." This fixture's
    // content genuinely exceeds the cap, so the cap is the only thing that
    // can be refusing it.
    let content = vec![b'A'; (MAX_BINARY_BYTES + 1) as usize];
    let archive = tar_archive(&[tar_regular("bin/tunneld", &content)]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::EntryTooLarge(_))),
        "expected EntryTooLarge, got {result:?}"
    );
}
// Mutation: in `parse_entries`, delete the `if copied > MAX_BINARY_BYTES {
// return Err(BundleError::EntryTooLarge(display)); }` check that runs after
// draining a target entry's content. Run: with this fixture's content
// genuinely present, `validate_bundle` then returns `Ok` — a
// `MAX_BINARY_BYTES + 1`-byte entry is accepted and reported as a
// `DeployTarget` of that size. This test's `matches!` fails because `result`
// is `Ok`, not because of the wrong error variant, which is the point: this
// fixture can only fail this way, unlike the old declared-size-only one.
// Reverted after confirming the failure.

#[test]
fn meta_json_claims_are_captured_as_claims() {
    let manifest = validate_bundle(Cursor::new(valid_bundle_bytes())).expect("valid bundle parses");
    assert_eq!(manifest.claimed_commit(), Some("abc123"));
    assert_eq!(manifest.claimed_summary(), Some("a build"));
}
// Mutation: in `parse_entries`, change the `meta.json` branch so it still
// recognises and consumes the entry (`continue`s past it, so it is not
// rejected as `OutsideAllowlist`) but never assigns `claimed_commit` /
// `claimed_summary` from the parsed `MetaJson` — i.e. drop the two
// assignment lines after `serde_json::from_slice`. Run: both fields come
// back `None` and this test's `assert_eq!` calls fail. Reverted after
// confirming the failure.

#[test]
fn pax_size_override_is_not_trusted_for_the_reported_target_bytes() {
    // The ustar header's own size field says 0 — a deliberate lie, matching
    // review-round evidence of a 65 MiB `bin/tunneld` reported as
    // `DeployTarget { bytes: 0 }`. A preceding PAX extension record says the
    // real size is 20, and 20 real bytes actually follow. `tar-rs` prefers
    // the PAX value for everything it does with this entry's content
    // (including how far `io::copy` reads); this module must not read
    // *either* declared value for the cap or the reported size, only the
    // count of bytes it actually copied.
    let content = vec![b'A'; 20];
    let pax = tar_pax_header(&[("size", "20")]);
    let file = tar_regular_with_declared_size("bin/tunneld", 0, &content);
    let archive = tar_archive(&[pax, file]);

    let manifest = validate_bundle(Cursor::new(archive)).expect("valid bundle parses");
    assert_eq!(
        manifest.targets().to_vec(),
        vec![DeployTarget {
            name: "bin/tunneld".to_string(),
            bytes: 20,
        }],
        "expected the real 20 bytes actually read, not the header's declared 0"
    );
}
// Mutation: in `parse_entries`, replace `io::copy(&mut entry, &mut
// io::sink())?` (and the `copied` it returns) with `entry.header().size()?`
// — i.e. go back to trusting the raw ustar header field for both the cap
// check and `target_bytes` accumulation. Run: this fixture's header claims
// 0, so the accumulated size becomes 0 instead of 20, and this test's
// `assert_eq!` fails (`DeployTarget { bytes: 0 }` vs the expected `bytes:
// 20`). Reverted after confirming the failure.

#[test]
fn trailing_data_after_end_of_archive_is_refused() {
    let archive = tar_archive_with_trailing(
        &[tar_regular("bin/tunneld", b"tunneld-binary-bytes")],
        b"this-is-not-zero-padding-it-is-a-second-archive-or-garbage",
    );

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::TrailingData)),
        "expected TrailingData, got {result:?}"
    );
}
// Mutation: in `validate_bundle`, replace the call to
// `drain_trailing_zeros(&mut hashing)` with the original
// `io::copy(&mut hashing, &mut io::sink())` (drain without checking
// zero-ness). Run: the non-zero trailing bytes are then hashed in silence
// and `validate_bundle` returns `Ok` — this test's `matches!` fails because
// `result` is `Ok`. Reverted after confirming the failure.

#[test]
fn duplicate_path_is_refused() {
    let archive = tar_archive(&[
        tar_regular("bin/tunneld", b"first-copy"),
        tar_regular("bin/tunneld", b"second-copy-different-bytes"),
    ]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::DuplicateEntry(_))),
        "expected DuplicateEntry, got {result:?}"
    );
}
// Mutation: in `parse_entries`, remove the `if !seen_paths.insert(canon.
// clone()) { return Err(BundleError::DuplicateEntry(display)); }` check.
// Run: the two `bin/tunneld` entries are then both accepted and their sizes
// summed into one `DeployTarget { name: "bin/tunneld", bytes: 37 }` — a
// number no installed file will ever have, since only the second entry's
// bytes are what actually gets installed at that path. `result` comes back
// `Ok`, so this test's `matches!` fails. Reverted after confirming the
// failure.

#[test]
fn empty_bundle_is_refused() {
    let no_entries = tar_archive(&[]);
    let result = validate_bundle(Cursor::new(no_entries));
    assert!(
        matches!(result, Err(BundleError::EmptyBundle)),
        "expected EmptyBundle for an archive with no entries, got {result:?}"
    );

    let only_meta = tar_archive(&[tar_regular("meta.json", br#"{"commit":"abc"}"#)]);
    let result = validate_bundle(Cursor::new(only_meta));
    assert!(
        matches!(result, Err(BundleError::EmptyBundle)),
        "expected EmptyBundle for a bundle naming no target, got {result:?}"
    );
}
// Mutation: in `parse_entries`, remove the `if targets.is_empty() { return
// Err(BundleError::EmptyBundle); }` check before the final `Ok(BundleManifest
// { .. })`. Run: both archives above (no entries at all, and a bundle
// carrying only `meta.json`) then validate as `Ok` with an empty `targets`
// vector — a card built from either would ask the operator to approve a
// deploy that installs nothing. Both assertions in this test fail because
// `result` is `Ok`. Reverted after confirming the failure.

// ---------------------------------------------------- truncation (addendum)
//
// A stream cut off partway through a tar archive is not always caught as an
// ordinary read failure. `tar-rs`'s own entry scanner treats "found a real
// end-of-archive marker" and "the stream has no more bytes at all" as the
// same signal — it stops looking for entries either way, without error. A
// complete bundle from this crate's own stager always ends with the
// standard two all-zero 512-byte blocks; the parser only ever consumes the
// first of those before concluding "no more entries," so a genuinely
// complete bundle always has exactly one more full zero block still sitting
// unread when the entry loop returns. A truncated one does not — whatever
// is left, if anything, is under one full block. That is the property these
// tests exercise, at the three shapes a truncation can take: mid-block
// (already an ordinary I/O failure, included here as the baseline that
// truncation is not always this bug), and the two block-aligned cuts that
// used to validate as `Ok`.

#[test]
fn truncated_mid_entry_is_refused() {
    // Cut inside the very first entry's own header block (offset 300, well
    // short of the 512 bytes a header needs) — not block-aligned, so this
    // is the "ordinary" truncation shape: tar-rs's own `try_read_all` gets
    // some bytes but not a full block and reports a read failure directly,
    // with no dependence on the fix this file's other two truncation tests
    // are about.
    let full = valid_bundle_bytes();
    let cut = full[..300].to_vec();

    let result = validate_bundle(Cursor::new(cut));
    assert!(result.is_err(), "expected refusal, got {result:?}");
}

#[test]
fn truncated_exactly_after_the_last_entry_is_refused() {
    // Cut at exactly the byte offset where the real entries end and the
    // end-of-archive marker would begin — zero terminator bytes present at
    // all. Every real entry parses fine; the parser then asks for the next
    // header, gets nothing, and (pre-fix) reported that identically to a
    // genuinely complete archive. This is the block-aligned cut named in
    // the addendum: the one place a truncation was invisible to ordinary
    // I/O failure.
    let entries = valid_bundle_entries();
    let cut = tar_entries_only(&entries);
    assert_eq!(
        cut.len() % 512,
        0,
        "the cut point itself must be block-aligned for this test to mean anything"
    );

    let result = validate_bundle(Cursor::new(cut));
    assert!(
        matches!(result, Err(BundleError::Truncated)),
        "expected Truncated, got {result:?}"
    );
}

#[test]
fn truncated_after_one_zero_block_is_refused() {
    // Cut after the *first* of the two standard terminator blocks, before
    // the second — the shape a stager that only kept half the marker (or an
    // attacker choosing exactly where a live stream drops) would produce.
    // The parser reads that first block, recognises it as the marker, stops
    // — having already consumed it — and (pre-fix) left nothing for the
    // trailing-bytes check to object to, identical in effect to the
    // zero-terminator-bytes case above but arrived at differently: this one
    // exercises that the fix's length threshold is measured against what is
    // left in the stream *after* the parser's own internal consumption, not
    // against some naive tally of "was there a zero block anywhere."
    let entries = valid_bundle_entries();
    let mut cut = tar_entries_only(&entries);
    cut.extend(std::iter::repeat_n(0u8, 512));

    let result = validate_bundle(Cursor::new(cut));
    assert!(
        matches!(result, Err(BundleError::Truncated)),
        "expected Truncated, got {result:?}"
    );
}
// Mutation (for both block-aligned tests above): in `drain_trailing_zeros`,
// remove the `if total < TAR_BLOCK_BYTES { return Err(BundleError::
// Truncated); }` check, leaving only the zero-byte check. Run: both tests
// failed — `truncated_exactly_after_the_last_entry_is_refused` because
// `validate_bundle` returned `Ok` (0 trailing bytes, vacuously "all zero"),
// and `truncated_after_one_zero_block_is_refused` for the identical reason
// (also 0 bytes remain after the parser's own internal consumption of the
// one block it found). Both reverted after confirming the failure; the mutation
// produced `Ok(BundleManifest { .. })` where the test expects an error.

#[test]
fn well_formed_bundle_still_validates_after_the_truncation_fix() {
    // The positive case the truncation fix must not break: a real,
    // properly terminated multi-entry bundle is still `Ok`. Named and
    // asserted on its own rather than left implicit in the other tests that
    // happen to use `valid_bundle_bytes()`, because an over-strict version
    // of the fix (see the mutation note below) is exactly the kind of
    // regression a truncation-focused test suite could miss if nothing here
    // insists a *complete* bundle keeps validating.
    let manifest = validate_bundle(Cursor::new(valid_bundle_bytes())).expect("valid bundle parses");
    assert_eq!(manifest.targets().len(), 4);
}
// Mutation demonstrating over-strictness, not the fix's own bug: in
// `drain_trailing_zeros`, change the threshold from `total < TAR_BLOCK_BYTES`
// to `total < 2 * TAR_BLOCK_BYTES` (requiring a full second *pair* of zero
// blocks, rather than the one full block that is actually all that is ever
// left after the parser's own internal consumption of the first). Run:
// `well_formed_bundle_still_validates_after_the_truncation_fix` failed —
// `valid_bundle_bytes()`'s own standard two-zero-block terminator leaves
// exactly one block (512 bytes) for the drain to see, which is short of the
// mutated 1024-byte threshold, so even a genuinely complete bundle was
// refused. Reverted after confirming the failure; this is the check that
// the chosen threshold (one block) is correct and not merely "the larger
// number felt safer."

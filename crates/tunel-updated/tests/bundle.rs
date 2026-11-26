//! Tests for the bundle format: which hostile or malformed tar streams
//! `validate_bundle` refuses.
//!
//! The fixtures build raw tar bytes by hand instead of through
//! `tar::Builder`, because `tar::Builder` refuses a `..` component before
//! writing it, and `validate_bundle` must be the check that refuses it. An
//! untrusted bundle may come from any tool, so the fixtures do not rely on a
//! well-behaved writer either.

use std::io::Cursor;

use sha2::{Digest, Sha256};

use proto::update::DeployTarget;
use tunel_updated::bundle::{validate_bundle, BundleError, MAX_BINARY_BYTES};

fn octal_field(value: u64, width: usize) -> Vec<u8> {
    let digits = width - 1;
    let s = format!("{:0width$o}", value, width = digits);
    let mut out = s.into_bytes();
    out.push(0);
    out
}

/// One 512-byte USTAR header, built field by field so that it can hold a name
/// the parser must refuse, such as one with a `..` component.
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

    // POSIX computes the checksum with the checksum field set to eight
    // spaces, then writes it over that field.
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

/// The entries concatenated, with no end-of-archive marker. Separate from
/// [`tar_archive`] so a truncation test can compute its cut offset from the
/// entries instead of using a fixed number.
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

/// An archive with `extra` appended after its end-of-archive marker, for
/// testing `BundleError::TrailingData`.
fn tar_archive_with_trailing(entries: &[Vec<u8>], extra: &[u8]) -> Vec<u8> {
    let mut out = tar_archive(entries);
    out.extend_from_slice(extra);
    out
}

/// One PAX extended-header record, `"<len> <key>=<value>\n"`, where `len` is
/// the decimal length of the whole record including its own digits. Adding
/// the digits can change the length, so the loop iterates until the length
/// stops changing.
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

/// A PAX local-extension entry (typeflag `x`) carrying `records`. In the
/// POSIX PAX format it precedes the file entry it describes, and the tar
/// parser applies it as metadata to the *next* entry instead of returning it
/// as an entry.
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

/// A regular-file entry whose ustar header declares `declared_header_size`,
/// followed by `content` of any length. A PAX `size` override, or any false
/// size, needs the header field and the bytes present to differ.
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

/// The entries of a well-formed test bundle. [`valid_bundle_bytes`] and the
/// truncation tests share them, so the truncation tests compute their cut
/// points from the same entries the complete bundle carries.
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

#[test]
fn escape_path_is_refused() {
    // The first component of `pwa/../../etc/passwd` is `pwa`, so this path
    // passes a check that compares the path text with an allowed prefix
    // instead of walking components. A path such as `../escape` starts under
    // no prefix, so the allowlist refuses it whether or not the component
    // walk runs, and it cannot detect that regression.
    let archive = tar_archive(&[
        tar_regular("bin/tunneld", b"tunneld-binary-bytes"),
        tar_regular("pwa/../../etc/passwd", b"whatever"),
    ]);

    let result = validate_bundle(Cursor::new(archive));
    // Whichever check refuses it, a path outside the bundle's tree is never
    // accepted.
    assert!(result.is_err(), "expected refusal, got {result:?}");
    // The component walk in `check_relative_path` refuses it first.
    assert!(
        matches!(result, Err(BundleError::PathEscape(_))),
        "expected PathEscape, got {result:?}"
    );
}
// Mutation: make `check_relative_path` return `Ok(())` for every path. Run:
// The `PathEscape` assertion fails, but `result.is_err()` still holds, because
// `canonical_str` in `src/bundle.rs` also walks `path.components()` and
// returns `None` at the first non-`Normal` component, so the error becomes
// `OutsideAllowlist`. Two checks reject a non-`Normal` component, and
// removing one leaves the path refused.
//
// The path is chosen against a different regression: `classify_target` or
// `canonical_str` comparing the raw path text (for example
// `display.starts_with("pwa/")`) instead of the walked components. No
// mutation here changes both functions at once, so this test shows only that
// the current `check_relative_path` and `canonical_str` together refuse the
// path.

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
// return Err(BundleError::Symlink(display))` arm, so a symlink reaches the
// `_ => NotRegularFile` arm. Run: the error becomes `NotRegularFile` and the
// assertion fails.
// Reverted after confirming the failure.

#[test]
fn valid_bundle_sha256_matches_independent_hash() {
    let bytes = valid_bundle_bytes();
    let want = hex::encode(Sha256::digest(&bytes));

    let manifest = validate_bundle(Cursor::new(bytes)).expect("valid bundle parses");
    assert_eq!(manifest.sha256(), want);
}
// Mutation: in `validate_bundle`, delete the `drain_trailing_zeros(&mut
// hashing)` call after `parse_entries` returns. The digest then covers only
// the headers and content the tar parser read, not the trailing
// end-of-archive blocks, and differs from the hash of the whole stream. Run:
// this test failed with a mismatched hex string, then the drain step was
// restored. Keeping the drain but skipping its zero-byte check leaves this
// digest correct. That mutation is caught by
// `trailing_data_after_end_of_archive_is_refused`.

/// Property: a bundle cannot carry either root component.
///
/// `tunel-updated` installs software as root, and `tunel-wg-helper`
/// reconfigures the network as root. A bundle that could carry either would
/// let a bad build replace the component that is meant to refuse it, and an
/// updater that installed a bad copy of itself could not be replaced by
/// another deploy. Both are installed by hand at the desk and are absent from
/// `ALLOWED_PREFIXES`. This test checks that absence in code.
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
    // A config file path: under none of the four prefixes and not
    // `meta.json`.
    let archive = tar_archive(&[tar_regular("etc/tunel-updated.toml", b"listen = true")]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::OutsideAllowlist(_))),
        "expected OutsideAllowlist, got {result:?}"
    );
}
// Mutation: make `classify_target` return `Some(3)` (the `pwa/` slot)
// instead of `None` for a path under no named prefix.
// Run: `etc/tunel-updated.toml` is accepted as a `pwa/` asset, `result` is `Ok`,
// and the `matches!` fails.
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
// Mutation: in `parse_entries`, add `| tar::EntryType::Directory` to the
// `tar::EntryType::Regular` arm. Run: the type check accepts the `pwa/` entry, but
// its canonical path `pwa` has nothing after the `pwa/` prefix, so it is
// refused as `OutsideAllowlist` instead of `NotRegularFile`, and the
// `matches!` fails on the variant.
// Reverted after confirming the failure.

#[test]
fn entry_over_binary_cap_is_refused() {
    // The content bytes are present, not only declared in the header. A
    // header that declares an oversized length with no bytes behind it fails
    // with a truncated-stream I/O error even without the cap, so it cannot
    // show that the cap refused it. Here only the cap can refuse the entry.
    let content = vec![b'A'; (MAX_BINARY_BYTES + 1) as usize];
    let archive = tar_archive(&[tar_regular("bin/tunneld", &content)]);

    let result = validate_bundle(Cursor::new(archive));
    assert!(
        matches!(result, Err(BundleError::EntryTooLarge(_))),
        "expected EntryTooLarge, got {result:?}"
    );
}
// Mutation: in `parse_entries`, delete the `if copied > MAX_BINARY_BYTES {
// return Err(BundleError::EntryTooLarge(display)); }` check after a target
// entry's content is drained. Run: `validate_bundle` returns `Ok` with a
// `DeployTarget` of `MAX_BINARY_BYTES + 1` bytes, and the `matches!` fails
// because `result` is `Ok`, not because of another error variant.
// Reverted after confirming the failure.

#[test]
fn meta_json_claims_are_captured_as_claims() {
    let manifest = validate_bundle(Cursor::new(valid_bundle_bytes())).expect("valid bundle parses");
    assert_eq!(manifest.claimed_commit(), Some("abc123"));
    assert_eq!(manifest.claimed_summary(), Some("a build"));
}
// Mutation: in the `meta.json` branch of `parse_entries`, keep the
// `continue` but drop the two lines after `serde_json::from_slice` that
// assign `claimed_commit` and `claimed_summary`. Run: both fields are `None` and
// the `assert_eq!` calls fail.
// Reverted after confirming the failure.

#[test]
fn pax_size_override_is_not_trusted_for_the_reported_target_bytes() {
    // The ustar header's size field is 0, which is false. A 65 MiB
    // `bin/tunneld` was once observed reported as `DeployTarget { bytes: 0 }`
    // this way. A PAX record before the entry gives the size as 20, and 20
    // bytes follow. `tar-rs` uses the PAX value for reading this entry's
    // content, including how far `io::copy` reads. The cap and the reported
    // size must use neither declared value, only the count of bytes copied.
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
// io::sink())?` and the `copied` it returns with `entry.header().size()?`,
// so the cap and `target_bytes` use the ustar header field. Run: the header
// declares 0, and the `assert_eq!` fails with `bytes: 0` instead of
// `bytes: 20`.
// Reverted after confirming the failure.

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
// Mutation: in `validate_bundle`, replace `drain_trailing_zeros(&mut
// hashing)` with `io::copy(&mut hashing, &mut io::sink())`, which drains
// without checking for zeros. Run: the non-zero trailing bytes are hashed,
// `validate_bundle` returns `Ok`, and the `matches!` fails.
// Reverted after confirming the failure.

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
// Run: both `bin/tunneld` entries are accepted and their sizes summed into
// `DeployTarget { name: "bin/tunneld", bytes: 37 }`, a size no installed
// file has, because only the second entry's bytes are installed at that
// path. `result` is `Ok` and the `matches!` fails.
// Reverted after confirming the failure.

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
// Err(BundleError::EmptyBundle); }` check. Run: both archives (no entries, and
// only `meta.json`) validate as `Ok` with empty `targets`, and a card built
// from either would ask the operator to approve a deploy that installs
// nothing. Both assertions fail.
// Reverted after confirming the failure.

// Truncation.
//
// A stream cut partway through a tar archive does not always produce a read
// error. The `tar-rs` entry iterator stops without error both at an
// end-of-archive marker and at the end of the stream. A complete bundle ends
// with two all-zero 512-byte blocks, and the parser consumes only the first
// before it stops, so one full zero block remains unread when the entry loop
// returns. A truncated stream leaves less than one block. The tests below
// cover the three places a cut can fall: inside a block (a read error, the
// baseline), and the two block-aligned cuts that `validate_bundle` accepted
// as `Ok` before the one-block check in `drain_trailing_zeros`.

#[test]
fn truncated_mid_entry_is_refused() {
    // The cut falls inside the first header block (offset 300 of 512), so
    // `tar-rs`'s `try_read_all` reads a partial block and reports a read
    // error. This refusal does not depend on the one-block check.
    let full = valid_bundle_bytes();
    let cut = full[..300].to_vec();

    let result = validate_bundle(Cursor::new(cut));
    assert!(result.is_err(), "expected refusal, got {result:?}");
}

#[test]
fn truncated_exactly_after_the_last_entry_is_refused() {
    // The cut falls where the entries end and the end-of-archive marker
    // would begin, so no terminator bytes are present. Every entry parses,
    // and the parser finds no next header. Without the one-block check this
    // reads exactly like a complete archive.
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
    // The cut falls after the first of the two terminator blocks, as a
    // stager that wrote half the marker, or an attacker who chose where the
    // stream ends, would produce. The parser consumes that block as the
    // marker and stops, leaving zero bytes for `drain_trailing_zeros`. The
    // test checks that the one-block threshold counts the bytes left after
    // the parser's consumption, not whether any zero block appeared.
    let entries = valid_bundle_entries();
    let mut cut = tar_entries_only(&entries);
    cut.extend(std::iter::repeat_n(0u8, 512));

    let result = validate_bundle(Cursor::new(cut));
    assert!(
        matches!(result, Err(BundleError::Truncated)),
        "expected Truncated, got {result:?}"
    );
}
// Mutation for both block-aligned tests: in `drain_trailing_zeros`, remove
// the `if total < TAR_BLOCK_BYTES { return Err(BundleError::Truncated); }`
// check, leaving only the zero-byte check. Run: both tests failed, because
// 0 bytes remain after the parser stops, an empty remainder passes the zero-byte
// check, and `validate_bundle` returned `Ok(BundleManifest { .. })`.
// Both reverted after confirming the failure.

#[test]
fn well_formed_bundle_still_validates_after_the_truncation_fix() {
    // A complete, properly terminated bundle still validates. This is a test
    // of its own, not left to the tests that call `valid_bundle_bytes()`, so
    // an over-strict threshold (the mutation below) fails a test named for
    // it.
    let manifest = validate_bundle(Cursor::new(valid_bundle_bytes())).expect("valid bundle parses");
    assert_eq!(manifest.targets().len(), 4);
}
// Mutation for over-strictness: in `drain_trailing_zeros`, change the
// threshold from `total < TAR_BLOCK_BYTES` to `total < 2 * TAR_BLOCK_BYTES`.
// Run: the standard two-block terminator leaves one block (512 bytes) after the
// parser consumes the first, which is below the mutated 1024-byte threshold,
// so the complete bundle was refused and the test failed. The threshold of one
// block is therefore the largest one a complete bundle passes.
// Reverted after confirming the failure.

//! The desk key ceremony: filing a submitted deploy key as a candidate, and
//! promoting a candidate into the pinned signer set.
//!
//! Both functions delegate to [`crate::store::Store`]. This module stores
//! nothing and parses no key material. It gives `card.rs`'s `Enroll` handler
//! and `main.rs`'s `trust` subcommand one call each, so neither reaches into
//! the rest of `Store` (`pinned_signers`, staging, the log).
//!
//! **Invariant:** a submitted key is filed as a candidate and is not trusted
//! until [`promote`] runs. [`promote`] moves only a key that
//! [`record_candidate`] filed under a fingerprint computed from the key's own
//! bytes (see [`crate::store::Store::trust_candidate`]). Accepting the
//! fingerprint as a separate argument would let two different keys share a
//! filename the operator never compared. Only
//! [`crate::store::Store::promote_candidate`] writes into `signers/`. A module
//! that wrote a submitted key straight into `signers/` would let
//! `verify::verify_deploy` accept a deploy signed by a key the operator never
//! compared by eye. `tests/ceremony.rs` tests this end to end against
//! `verify::verify_deploy`.

use crate::store::Store;

/// Records `deploy_pub` as a candidate deploy-signing key, not yet trusted,
/// and returns the fingerprint the operator compares by eye: the first 8 hex
/// characters of the SHA-256 of the key's text. A `deploy_enroll` frame
/// (`card.rs`'s `Enroll` handler) calls this with the phone's new deploy
/// public key. A deploy signed by that key does not verify until [`promote`]
/// runs for the same fingerprint. [`Store::trust_candidate`] applies the
/// resubmission and collision rules.
pub fn record_candidate(store: &Store, deploy_pub: &str) -> anyhow::Result<String> {
    store.trust_candidate(deploy_pub)
}

/// Moves the candidate filed under `fingerprint` into the pinned signer set.
/// `tunel-updated trust <fingerprint>` runs this after the operator has
/// compared the fingerprint on the phone with the one printed at the desk.
/// [`Store::promote_candidate`] also refuses a small-order ("weak") ed25519
/// point, and its doc comment explains why that check runs when a key is
/// pinned.
pub fn promote(store: &Store, fingerprint: &str) -> anyhow::Result<()> {
    store.promote_candidate(fingerprint)
}

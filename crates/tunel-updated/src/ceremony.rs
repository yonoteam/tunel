//! The desk key ceremony, named as its own domain rather than folded into
//! `store.rs`'s generic candidate/signer plumbing.
//!
//! Two calls, both thin delegations to [`crate::store::Store`]'s own
//! candidate/signer methods — this module adds no storage of its own and
//! parses no key material itself. It exists so `card.rs`'s `Enroll` handler
//! and `main.rs`'s `trust` subcommand each call one function named for what
//! the desk is actually doing (recording a submission, promoting a trusted
//! one) rather than reaching past this module into `Store`'s wider surface,
//! which also exposes `pinned_signers` and the staging/log methods this
//! ceremony has no business touching.
//!
//! **The desk-gate property this module must never weaken:** a candidate key
//! is *filed*, never *trusted*, until [`promote`] runs — and [`promote`]
//! only ever moves a key that [`record_candidate`] already filed under a
//! fingerprint *the key's own bytes* determined (see
//! [`crate::store::Store::trust_candidate`]'s doc comment for why the
//! fingerprint is derived, never accepted as a separate argument: accepting
//! one would let two different keys collide on a filename an operator's eye
//! never actually distinguished). Neither function here writes into
//! `signers/` directly — only [`crate::store::Store::promote_candidate`]
//! does, and only for a key this same module already ran through
//! [`record_candidate`]'s `trust_candidate` call. A version of this module
//! that instead wrote a submitted key straight into `signers/` would verify
//! a deploy signed by a key the operator never compared by eye — see
//! `tests/ceremony.rs` for the end-to-end test pinning this against
//! `verify::verify_deploy` itself, not merely against this module's own
//! return values.

use crate::store::Store;

/// Records `deploy_pub` as a candidate deploy-signing key, not yet trusted,
/// and returns the fingerprint the desk compares by eye — the first 8 hex
/// characters of the key's own SHA-256. This is what a `deploy_enroll` frame
/// (`card.rs`'s `Enroll` handler) turns into: the phone's freshly generated
/// deploy keypair is filed here, and nothing about a deploy signed by it
/// verifies until [`promote`] runs against the same fingerprint.
///
/// Delegates entirely to [`Store::trust_candidate`] — see that method's own
/// doc comment for the resubmission and collision rules it applies.
pub fn record_candidate(store: &Store, deploy_pub: &str) -> anyhow::Result<String> {
    store.trust_candidate(deploy_pub)
}

/// Promotes the candidate filed under `fingerprint` into the pinned signer
/// set — what `tunel-updated trust <fingerprint>` runs after the operator has
/// compared the fingerprint on the phone's screen against the one printed at
/// the desk. Delegates entirely to [`Store::promote_candidate`], including
/// its refusal of a small-order ("weak") ed25519 point — see that method's
/// own doc comment for why that check belongs at the point a key is pinned
/// rather than only at the point a signature is later checked.
pub fn promote(store: &Store, fingerprint: &str) -> anyhow::Result<()> {
    store.promote_candidate(fingerprint)
}

//! Moved to `proto::lockfile`, and re-exported here so the callers in this
//! crate keep naming it where they always have.
//!
//! It went to `proto` because the tunnel daemon's device registry has the same
//! two-writer shape this crate's registry does — a daemon and a command-line
//! process rewriting one JSON file — and a copy would have been two places
//! carrying the same two gaps (no parent-directory fsync, no hook for
//! restoring ownership after a root-run command), both of which are closed in
//! the shared version.

pub use proto::lockfile::*;

//! Re-exports `proto::lockfile`, so callers in this crate keep the
//! `crate::lockfile` path.
//!
//! The module lives in `proto` because the tunnel daemon's device registry is
//! written the same way as this crate's registry: a daemon and a command-line
//! process both rewrite one JSON file. One shared copy carries the
//! parent-directory fsync and the hook that restores file ownership after a
//! command run as root, so neither copy can lack them.

pub use proto::lockfile::*;

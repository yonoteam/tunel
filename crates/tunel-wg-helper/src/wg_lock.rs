//! The one lock every writer of `wg0.conf` takes.
//!
//! Four commands rewrite that file and one daemon does too: `tunneld
//! wg-enroll` and `tunneld add-device` append a peer block, `tunneld
//! wg-revoke` and the desk `tunneld revoke` take one out, and this helper takes
//! one out for a phone. Each is a read, a decision made from what was read (the
//! next free address, the block to drop), and a write. Two of them interleaved
//! give two devices the same address, or put back a block the other had just
//! removed. So each holds this lock from its read to its write.
//!
//! The lock is on `wg0.conf.lock` beside the config, never on the config
//! itself: the removal path replaces the file by renaming a new one over it,
//! and a lock on the old inode would not be seen by a process that opens the
//! new one. Beside the config also means it is inside the one directory the
//! helper's unit is allowed to write, `/etc/wireguard`.

use std::path::{Path, PathBuf};

/// Where the lock for `conf` lives: `wg0.conf` gives `wg0.conf.lock`.
pub fn lock_path(conf: &Path) -> PathBuf {
    proto::lockfile::sibling(conf, ".lock")
}

/// Waits for every other writer of `conf` and holds them off until the value
/// is dropped.
pub fn hold(conf: &Path) -> anyhow::Result<proto::lockfile::FileLock> {
    proto::lockfile::exclusive(&lock_path(conf), true)
}

/// Takes the lock only if nobody holds it. For tests that prove a writer
/// waits, and for nothing in production.
pub fn try_hold(conf: &Path) -> anyhow::Result<proto::lockfile::FileLock> {
    proto::lockfile::exclusive(&lock_path(conf), false)
}

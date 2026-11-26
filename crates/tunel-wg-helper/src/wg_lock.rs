//! All writers hold this lock from reading `wg0.conf` through writing it:
//! the `tunneld wg-enroll` and `add-device` commands append peer blocks, the
//! `wg-revoke` and desk `revoke` commands remove them, and this helper removes
//! them for phone requests. Interleaved reads and writes could allocate one
//! address twice or restore a removed block.
//!
//! Lock the sibling `wg0.conf.lock`, since removal replaces the config by rename.
//! A lock on the replaced inode would not serialize writers opening the new
//! file. The sibling also stays within `/etc/wireguard`, the directory the
//! helper's unit permits it to write.

use std::path::{Path, PathBuf};

pub fn lock_path(conf: &Path) -> PathBuf {
    proto::lockfile::sibling(conf, ".lock")
}

/// The returned guard holds the exclusive writer lock until it is dropped.
pub fn hold(conf: &Path) -> anyhow::Result<proto::lockfile::FileLock> {
    proto::lockfile::exclusive(&lock_path(conf), true)
}

/// Tests use nonblocking acquisition to prove writers wait. Production uses `hold`.
pub fn try_hold(conf: &Path) -> anyhow::Result<proto::lockfile::FileLock> {
    proto::lockfile::exclusive(&lock_path(conf), false)
}

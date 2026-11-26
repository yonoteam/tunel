//! Advisory whole-file locks that order writers in different processes.
//!
//! The module is in `proto` because both daemons need it. The control plane's
//! registry is written by its daemon and by the operator CLI, and only one
//! daemon at a time may own the adapter socket and the store. The tunnel
//! daemon's device registry is written by the daemon, by `tunneld issue-token`
//! and by `tunneld pair`. The code is shared rather than copied so that a fix
//! applies to both registries, as the parent-directory fsync and the hook that
//! restores file ownership after a root-run command both did.
//!
//! In every case the lock is taken on a separate stable file that is only
//! ever created and locked, never renamed over. Locking the file the writers
//! replace would exclude nobody: `rename` puts a new inode at the path, so a
//! process that opens the path afterwards locks a different inode.

use std::fs::File;
use std::os::unix::io::AsRawFd as _;
use std::path::Path;

/// Holds the lock until dropped: `flock` is released when the last descriptor
/// for the open file description is closed, and dropping this closes it.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

/// Opens `path`, creating it if needed, and takes an exclusive `flock` on it.
///
/// With `blocking`, the call waits for the current holder. Without it, a
/// contended lock returns `Err` immediately, which a singleton guard needs:
/// when another process holds the lock, the guard refuses to start instead of
/// waiting.
pub fn exclusive(path: &Path, blocking: bool) -> anyhow::Result<FileLock> {
    exclusive_owned(path, blocking, None)
}

/// Like [`exclusive`], and also sets the lock file's owner.
///
/// The first process to open the lock file creates it, mode 0600. When that
/// process is root (an installer running a pairing command against a registry
/// the daemon's own account owns), it leaves a root-owned 0600 file beside the
/// registry that the daemon can never open. Every later pairing, push
/// subscription and notification choice then fails on the lock, while the
/// data file stays readable. The caller therefore passes the owner of the
/// *data* file, and the lock file is given the same owner.
///
/// `None` skips the ownership change. That is the ordinary case, because a
/// process that is not root cannot chown.
pub fn exclusive_owned(
    path: &Path,
    blocking: bool,
    owner: Option<(u32, u32)>,
) -> anyhow::Result<FileLock> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            // The lock file sits beside owner-only data (the store is 0700,
            // the socket 0600). Its name and mtime reveal little, but no other
            // account needs to write it.
            .mode(0o600)
            .open(path)?
    };
    let op = libc::LOCK_EX | if blocking { 0 } else { libc::LOCK_NB };
    // SAFETY: `file` owns a valid descriptor for the duration of the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow::anyhow!("could not lock {}: {err}", path.display()));
    }
    // Done under the lock, so two processes cannot repair the ownership of the
    // same file at once. Done whether or not this call created the file,
    // because the state to repair is a lock file left by an earlier root run,
    // which already exists.
    if let Some((uid, gid)) = owner {
        if current_owner(path) != Some((uid, gid)) {
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(|e| {
                anyhow::anyhow!("could not give {} back to uid {uid}: {e}", path.display())
            })?;
        }
    }
    Ok(FileLock { _file: file })
}

fn current_owner(path: &Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt as _;
    let md = std::fs::metadata(path).ok()?;
    Some((md.uid(), md.gid()))
}

/// Appends `suffix` to the file name: `registry.json` with `.lock` is
/// `registry.json.lock`, a sibling file, not a replaced extension.
pub fn sibling(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Replaces `path` with `text` atomically, with mode 0600.
///
/// It is in this module because it complements the locks: a lock orders the
/// writers, and this function makes each write all-or-nothing. Every file
/// written this way holds state whose loss breaks a control: a registry holds
/// every resident's unit name or every enrolled device, and the pending set
/// holds every question a harness is blocked on.
pub fn write_replacing(path: &Path, text: &str) -> std::io::Result<()> {
    write_replacing_owned(path, text.as_bytes(), None)
}

/// Like [`write_replacing`], and also sets the published file's owner.
///
/// The owner is applied to the temporary file **before** the rename, so the
/// file is never published under the wrong owner. A command run as root
/// against a file the daemon's account owns needs this: otherwise root's new
/// file belongs to root, and the daemon can no longer write its own state.
///
/// The temporary name is unique to this writer. With a fixed name, two
/// processes writing the same file both truncate and fill one temporary, and
/// the rename, though atomic, publishes an interleaving of both that no later
/// load can parse.
///
/// The bytes are synced before the rename, because a crash between the write
/// and the rename would otherwise publish a zero-length file and break
/// whatever depended on it. The parent directory is synced after the rename,
/// because without that a crash can leave the directory naming the old inode,
/// or neither inode, with the new data on disk and unreachable.
///
/// Created with mode 0600 rather than the process umask, matching the store
/// beside it (0700) and the socket (0600). Every write creates a new inode, so
/// the mode never needs correcting afterwards.
pub fn write_replacing_owned(
    path: &Path,
    bytes: &[u8],
    owner: Option<(u32, u32)>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let suffix: [u8; 4] = {
        use rand::Rng as _;
        rand::thread_rng().gen()
    };
    let tmp = sibling(
        path,
        &format!(".{}.{}.tmp", std::process::id(), hex::encode(suffix)),
    );
    let written = (|| -> std::io::Result<()> {
        let mut fh = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        fh.write_all(bytes)?;
        fh.sync_all()?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&tmp, Some(uid), Some(gid)).map_err(|e| {
                std::io::Error::other(format!(
                    "could not give {} back to uid {uid}: {e}",
                    path.display()
                ))
            })?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent(path);
    Ok(())
}

/// Syncs the parent directory so the entry the rename created is durable.
///
/// Best effort: when the parent cannot be opened (a path with no directory
/// component, a filesystem that refuses `O_RDONLY` on a directory), the
/// rename is left unsynced, which every caller already tolerates. Failing the
/// write here would turn a durability improvement into a new way for a save
/// to fail.
fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(d) = std::fs::File::open(parent) {
            let _ = d.sync_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    /// A group no test account belongs to, so `chown` to it is refused for
    /// any account but root. The group is `daemon` on Debian and Ubuntu, and
    /// only the number matters.
    const UNREACHABLE_GID: u32 = 1;

    /// Exactly 0600: the lock sits beside data as sensitive as a private key,
    /// and checking only that the owner can write would also pass 0700 and
    /// 0666.
    #[test]
    fn a_lock_file_is_created_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json.lock");
        let _lock = exclusive(&path, false).unwrap();
        let md = std::fs::metadata(&path).unwrap();
        assert_eq!(md.permissions().mode() & 0o777, 0o600);
    }

    /// An `flock` belongs to an open file description, not to a process, so
    /// two opens of the same path in one process exclude each other. The same
    /// property stops a second `tunneld` process from writing the registry
    /// while the first holds it.
    #[test]
    fn a_second_opener_is_refused_while_the_first_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json.lock");
        let held = exclusive(&path, false).unwrap();
        assert!(
            exclusive(&path, false).is_err(),
            "a contended lock was handed out twice"
        );
        drop(held);
        assert!(
            exclusive(&path, false).is_ok(),
            "the lock was never released"
        );
    }

    #[test]
    fn a_replacement_publishes_the_bytes_owner_only_and_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        std::fs::write(&path, b"old").unwrap();
        write_replacing_owned(&path, b"new", None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let md = std::fs::metadata(&path).unwrap();
        assert_eq!(md.permissions().mode() & 0o777, 0o600);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("registry.json")]);
    }

    /// An ownership restore that fails is an error. The hook exists so that a
    /// file is never left where the account that writes it next cannot open
    /// it. Ignoring the failure would leave it there and report success: a
    /// lock file the daemon can never take, beside a readable data file.
    ///
    /// The restore is meant for a root-run command, and the gate does not run
    /// as root. A `chown` to a group this account does not belong to is the
    /// one way to make the call fail without root, so the test runs the
    /// `chown` branch on every gate run.
    #[test]
    fn a_lock_that_cannot_be_handed_over_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json.lock");
        let md = std::fs::metadata("/proc/self").unwrap();
        let err = exclusive_owned(&path, false, Some((md.uid(), UNREACHABLE_GID)))
            .expect_err("a lock left under the wrong owner was reported as taken");
        assert!(
            err.to_string().contains("registry.json.lock"),
            "the failure has to name the file: {err}"
        );
    }

    /// The same check for the data file, which also pins the order: ownership
    /// is applied to the temporary *before* the rename, so a failed restore
    /// leaves the old contents in place. With the `chown` moved after the
    /// rename, this test finds `new` on disk.
    #[test]
    fn a_replacement_that_cannot_be_handed_over_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        std::fs::write(&path, b"old").unwrap();
        let md = std::fs::metadata("/proc/self").unwrap();

        write_replacing_owned(&path, b"new", Some((md.uid(), UNREACHABLE_GID)))
            .expect_err("a file left under the wrong owner was reported as saved");

        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("registry.json")],
            "a failed save left its temporary behind"
        );
    }
}

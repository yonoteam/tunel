//! Advisory whole-file locks, used to order writers that live in different
//! processes.
//!
//! It lives in `proto` because both daemons have that shape. The control
//! plane's registry is written by its daemon and by the operator CLI, and only
//! one daemon at a time may own the adapter socket and the store; the tunnel
//! daemon's device registry is written by the daemon, by `tunneld issue-token`
//! and by `tunneld pair`. One of those registries learned this the expensive
//! way, and the primitive is shared rather than copied so that a fix reaches
//! both — the two gaps closed here (a parent-directory fsync, and a hook for
//! restoring file ownership after a root-run command) would otherwise have had
//! to be found twice.
//!
//! In every case the lock is taken on a *stable* file that is only ever
//! created and locked, never renamed over. Locking the file the writers
//! actually replace would be useless: `rename` puts a new inode at the path, so
//! a process that opens it afterwards holds a lock on a different inode and
//! excludes nobody.

use std::fs::File;
use std::os::unix::io::AsRawFd as _;
use std::path::Path;

/// Held for as long as the lock is: `flock` is released when the last
/// descriptor for the open file description is closed, which is what dropping
/// this does.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

/// Opens (creating if needed) `path` and takes an exclusive `flock` on it.
///
/// With `blocking` the call waits for whoever holds the lock; without it, a
/// contended lock returns `Err` immediately, which is what a singleton guard
/// wants — "someone else already owns this" is an answer, not a delay.
pub fn exclusive(path: &Path, blocking: bool) -> anyhow::Result<FileLock> {
    exclusive_owned(path, blocking, None)
}

/// `exclusive`, plus the owner the lock file has to end up belonging to.
///
/// The lock file is created by whoever opens it first, mode 0600. When that
/// first opener is root — an installer running a pairing command against a
/// registry the daemon's own account owns — a root-owned 0600 file is left
/// beside the registry, and the daemon can never open it again: every later
/// pairing, push subscription and notification choice then fails on a lock it
/// cannot take, with the data file itself perfectly readable. So the caller
/// passes the owner the *data* file is being kept at, and the lock follows it.
///
/// `None` means there is nothing to do, and that is the ordinary case: a
/// process that is not root cannot chown at all.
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
            // The lock file sits beside data that is owner-only (the store is
            // 0700, the socket 0600); its own name and mtime leak little, but
            // there is no reason for anyone else to be able to write it.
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
    // Under the lock, so two processes cannot both be repairing the ownership
    // of the same file. Unconditional rather than only-when-created: a lock
    // file left behind by an earlier root run is exactly the state this has to
    // repair, and it is already there by the time anyone notices.
    if let Some((uid, gid)) = owner {
        if current_owner(path) != Some((uid, gid)) {
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(|e| {
                anyhow::anyhow!("could not give {} back to uid {uid}: {e}", path.display())
            })?;
        }
    }
    Ok(FileLock { _file: file })
}

/// The owner of `path`, or `None` if it cannot be read.
fn current_owner(path: &Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt as _;
    let md = std::fs::metadata(path).ok()?;
    Some((md.uid(), md.gid()))
}

/// `path` with `suffix` appended to its file name — `registry.json` plus
/// `.lock` is `registry.json.lock`, a sibling of the file rather than a
/// replacement for its extension.
pub fn sibling(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Replaces `path` with `text`, atomically and owner-only.
///
/// Held here beside the locks because the two answer the same question from
/// opposite sides: the lock orders the writers, and this makes what any one of
/// them publishes indivisible. Every file written this way carries state whose
/// loss disarms something — a registry holds every resident's unit name or
/// every enrolled device, and the pending set holds every question a harness
/// is blocked on.
pub fn write_replacing(path: &Path, text: &str) -> std::io::Result<()> {
    write_replacing_owned(path, text.as_bytes(), None)
}

/// `write_replacing`, plus the owner the published file has to belong to.
///
/// `owner` is applied to the temporary **before** the rename, so the file is
/// never published under the wrong owner even for an instant. It is what a
/// command run as root against a file the daemon's account owns needs: root's
/// fresh file belongs to root, after which the daemon cannot write its own
/// state again.
///
/// The temporary name is unique to this writer. A fixed one is shared by every
/// process writing the same file: two of them truncate and fill it, and the
/// rename — atomic in itself — then publishes an interleaved mixture of both,
/// which no later load can parse.
///
/// The rename only means something once the bytes are down: a crash in between
/// would otherwise publish a zero-length file, which is exactly the state that
/// unarms whatever depended on it. And the rename itself only means something
/// once the *directory entry* is down, which is why the parent is fsynced
/// after it — without that, a crash can leave the directory still naming the
/// old inode, or naming neither, with the data safely on disk and unreachable.
///
/// Created owner-only rather than at the process umask, matching the store
/// beside it (0700) and the socket (0600). Every write creates a fresh inode,
/// so the mode applies by construction rather than needing a fix-up afterwards.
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

/// Flushes the directory entry the rename just published.
///
/// Best-effort: a parent that cannot be opened (a path with no directory
/// component, a filesystem that refuses `O_RDONLY` on a directory) leaves the
/// data exactly where the un-fsynced version left it, which is the behaviour
/// every caller already survives. Failing the write here would turn a
/// durability improvement into a new way for a save to fail.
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

    /// A group no test account is a member of, so `chown` to it is refused for
    /// anyone who is not root. `daemon` on Debian and Ubuntu; the number is
    /// what matters, not the name.
    const UNREACHABLE_GID: u32 = 1;

    /// Exactly 0600 — the lock sits beside data as sensitive as a private key,
    /// and "writable by its owner" is a property 0700 and 0666 share.
    #[test]
    fn a_lock_file_is_created_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json.lock");
        let _lock = exclusive(&path, false).unwrap();
        let md = std::fs::metadata(&path).unwrap();
        assert_eq!(md.permissions().mode() & 0o777, 0o600);
    }

    /// `flock` is held by an open file description, not by a process, so two
    /// opens of the same path exclude each other even here. That is the whole
    /// reason a second `tunneld` process cannot write the registry underneath
    /// the first.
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

    /// The published file carries the bytes and the mode, and nothing of the
    /// temporary is left beside it.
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

    /// A uid and a gid this account may hand a file to, and the gid it would
    /// otherwise have.
    ///
    /// The ownership restore exists for a root-run command, and root is not
    /// what the gate runs as. But the *group* half of the same `chown` call is
    /// something an ordinary account can make when it belongs to more than one
    /// group, so the branch is reachable here — otherwise these two tests
    /// would be code that has never been executed anywhere but a hand-run.
    /// An ownership restore that cannot be made is an error, not a shrug.
    ///
    /// The whole point of the hook is that a file must not be left where the
    /// account that has to write it next cannot open it. Swallowing the
    /// failure would put it exactly there and report success — a lock file the
    /// daemon can never take, with the data beside it perfectly readable.
    ///
    /// Uses a group this account does not belong to, which is the one way to
    /// make `chown` refuse without being root.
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

    /// The same for the data file, and it pins the ordering as well: the
    /// ownership is applied to the temporary *before* the rename, so a restore
    /// that fails leaves the old contents in place. Move the `chown` after the
    /// rename and this test finds `new` on disk.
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

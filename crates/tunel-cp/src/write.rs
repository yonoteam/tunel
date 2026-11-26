//! Saving a whole text file a device edited, inside one resident's working
//! directory.
//!
//! The file is written only if it still has the hash of the bytes the device
//! loaded. A resident works in the same directory and may have written the
//! file since, and a save over that would lose the resident's work with
//! nothing on screen to say so. A changed file is answered with its hash and
//! left alone; the phone keeps its draft and offers the choice.
//!
//! The write is atomic: the text goes to a temporary file in the same
//! directory, is synced, takes the original's permissions, and is renamed over
//! the original. A reader of the file sees the old bytes or the new ones,
//! never a mixture, and a crash leaves the old file.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use proto::write::EDIT_MAX_BYTES;
use sha2::{Digest, Sha256};

/// Why a save wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteRefusal {
    /// The file on disk is not the one the device loaded. Its hash now.
    Changed { disk_sha256: String },
    /// The text is larger than [`EDIT_MAX_BYTES`].
    TooLarge,
    /// The path names no regular file inside the root: absent, a directory,
    /// a socket, or a link that does not end at a regular file.
    NotAFile,
    /// The path leaves the root.
    Outside,
    /// The file could not be read or written. The cause is in the log.
    Unreadable,
    /// The file's permissions do not let this account write it.
    ReadOnly,
}

/// The daemon's one write lock, held from the hash check to the rename.
///
/// Without it two saves from one base could both pass the check before
/// either renamed, and the second would silently replace the first. Saves are
/// rare and short, so one lock for every file is enough. It is a leaf lock:
/// nothing else is taken while it is held.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Called with [`WRITE_LOCK`] held, after the hash check passed and before
/// anything is written, so a test can start a second save inside that window.
#[cfg(feature = "testing")]
type Hook = std::sync::Arc<dyn Fn() + Send + Sync>;
#[cfg(feature = "testing")]
static AFTER_CHECK: Mutex<Option<Hook>> = Mutex::new(None);

#[cfg(feature = "testing")]
pub(crate) fn set_after_check_hook(hook: Option<Hook>) {
    *AFTER_CHECK.lock().unwrap_or_else(|p| p.into_inner()) = hook;
}

/// Writes `text` over the file `requested` names inside `root`, if the file
/// on disk hashes to `base_sha256`. Returns the new file's hash.
///
/// `requested` is relative to `root` and is resolved by [`crate::read::resolve`],
/// the one interpreter of a device's path, so a save reaches exactly the files
/// a read reaches. A link inside the root to a file inside the root is
/// followed and the file it names is written; the link stays a link.
///
/// Nothing is created: a missing file is [`WriteRefusal::NotAFile`]. A file
/// with several hard links stops sharing its bytes with the others, because
/// the new text arrives by rename.
pub fn write_whole(
    root: &Path,
    requested: &str,
    base_sha256: &str,
    text: &str,
) -> Result<String, WriteRefusal> {
    if text.len() > EDIT_MAX_BYTES {
        return Err(WriteRefusal::TooLarge);
    }
    let path = match crate::read::resolve(root, requested) {
        Ok(path) => path,
        Err(err) if err.downcast_ref::<crate::browse::OutsideRoot>().is_some() => {
            return Err(WriteRefusal::Outside)
        }
        Err(err) => {
            tracing::warn!(requested, error = %err, "a save named a path that could not be resolved");
            return Err(WriteRefusal::Unreadable);
        }
    };
    let _held = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        Ok(_) => return Err(WriteRefusal::NotAFile),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(WriteRefusal::NotAFile)
        }
        Err(err) => {
            tracing::warn!(requested, error = %err, "a file to be saved could not be examined");
            return Err(WriteRefusal::Unreadable);
        }
    };
    // A rename needs only the directory's write permission, so a file its
    // permissions mark read-only would otherwise be replaced, and given its
    // old mode back. The check uses the effective identity, as the write would.
    if !writable(&path) {
        return Err(WriteRefusal::ReadOnly);
    }
    // A file past the ceiling cannot be the one an editor loaded, and hashing
    // it whole would hold the write lock for as long as it takes to read.
    if metadata.len() > EDIT_MAX_BYTES as u64 {
        return Err(WriteRefusal::Changed {
            disk_sha256: proto::payload::TOO_LARGE_TO_EDIT_SHA256.to_string(),
        });
    }
    let disk_sha256 = hash_file(&path).map_err(|err| {
        tracing::warn!(requested, error = %err, "a file to be saved could not be read");
        if err.raw_os_error() == Some(libc::ELOOP) {
            // Replaced by a link since it was examined.
            WriteRefusal::NotAFile
        } else {
            WriteRefusal::Unreadable
        }
    })?;
    if disk_sha256 != base_sha256 {
        return Err(WriteRefusal::Changed { disk_sha256 });
    }
    #[cfg(feature = "testing")]
    {
        let hook = AFTER_CHECK
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }
    replace(&path, &metadata, text).map_err(|err| {
        tracing::warn!(requested, error = %err, "a save could not be written");
        WriteRefusal::Unreadable
    })?;
    Ok(hex::encode(Sha256::digest(text.as_bytes())))
}

fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
    unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

/// Hashes the file without following a link at its last component, so a file
/// swapped for a link since it was examined is not read through the link.
fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// The longest part of the file's own name kept in the temporary name, so the
/// temporary name stays under the 255-byte limit of a file name.
const TEMP_NAME_KEEPS: usize = 200;

fn temp_path(path: &Path) -> std::io::Result<PathBuf> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("a resolved file has no directory"))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut keep = name.len().min(TEMP_NAME_KEEPS);
    while !name.is_char_boundary(keep) {
        keep -= 1;
    }
    let random = hex::encode(rand::random::<[u8; 8]>());
    Ok(dir.join(format!(".{}.tunel-write-{random}", &name[..keep])))
}

fn replace(path: &Path, original: &std::fs::Metadata, text: &str) -> std::io::Result<()> {
    let temp = temp_path(path)?;
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(original.permissions())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if let Err(err) = written {
        // The temporary file may not exist, if creating it is what failed.
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    // The rename is durable once the directory is synced. A failure here
    // leaves the new bytes in place, so it is not a failed save.
    if let Some(dir) = path.parent() {
        if let Err(err) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
            tracing::warn!(error = %err, "a saved file's directory could not be synced");
        }
    }
    Ok(())
}

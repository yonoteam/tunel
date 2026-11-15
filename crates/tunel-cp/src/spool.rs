//! The shim's on-disk backlog: records that could not be handed to the control
//! plane, held until they can be.
//!
//! Lives in the library rather than in the binary so its lifetime can be
//! tested directly. That lifetime is the whole subtlety: an empty spool is
//! litter, and a spool holding records is evidence.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;

/// Records that could not be delivered, held on disk until they can be.
///
/// On disk rather than in memory because it survives nothing else: the spool
/// exists for the seconds a control plane is restarting, and the file makes
/// the backlog visible to whoever is looking at the machine rather than hidden
/// inside a process's heap.
pub struct Spool {
    path: PathBuf,
    max_bytes: u64,
    /// Opened on first use, so a resident whose control plane never goes away
    /// never creates a file at all.
    file: Option<std::fs::File>,
    bytes: u64,
    dropped_records: u64,
    dropped_bytes: u64,
}

impl Spool {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes,
            file: None,
            bytes: 0,
            dropped_records: 0,
            dropped_bytes: 0,
        }
    }

    pub fn holding(&self) -> bool {
        self.bytes > 0 || self.dropped_records > 0
    }

    /// Bytes currently held on disk.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Records refused for want of room, and what they would have weighed.
    /// Counted rather than stored, so this is the only trace of them.
    pub fn dropped_records(&self) -> u64 {
        self.dropped_records
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// The ceiling, for the record the shim sends once a drain succeeds.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Clears the loss counters, once the loss they describe has been reported
    /// to the control plane. Until then they are the only record of it.
    pub fn forget_losses(&mut self) {
        self.dropped_records = 0;
        self.dropped_bytes = 0;
    }

    /// The spool holds the resident's own trace, which carries everything the
    /// harness said, so it is created owner-only — the same rule the registry
    /// and the trace store follow.
    fn file(&mut self) -> std::io::Result<&mut std::fs::File> {
        if self.file.is_none() {
            use std::os::unix::fs::OpenOptionsExt as _;
            // Truncating: a spool left behind by an earlier run of this model
            // describes a process that is gone, and replaying it would put
            // another resident's records on this one's trace.
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&self.path)?;
            self.file = Some(file);
        }
        Ok(self.file.as_mut().expect("just opened"))
    }

    /// Adds one line, or counts it as lost.
    ///
    /// The *newest* record is what a full spool drops. The records already
    /// held are the older half of the same outage and carry the context the
    /// later ones continue from, so dropping from the front would leave a
    /// transcript that starts mid-thought; and dropping the newest needs no
    /// rewrite of a file that is by then at its ceiling.
    pub fn push(&mut self, line: &str) {
        let len = line.len() as u64 + 1;
        if self.bytes + len > self.max_bytes {
            self.lost(len);
            return;
        }
        let appended = self.file().and_then(|f| {
            f.seek(SeekFrom::End(0))?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")
        });
        match appended {
            Ok(()) => self.bytes += len,
            Err(err) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %err,
                    "a trace record could not be spooled"
                );
                self.lost(len);
            }
        }
    }

    fn lost(&mut self, bytes: u64) {
        self.dropped_records += 1;
        self.dropped_bytes += bytes;
    }

    pub fn read_all(&mut self) -> std::io::Result<String> {
        let file = self.file()?;
        file.seek(SeekFrom::Start(0))?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    }

    /// Removes the file, if there is nothing left worth keeping.
    ///
    /// Called on the way out. Under systemd the spool lives on the unit's
    /// private tmpfs and dies with it, which is exactly the right lifetime;
    /// outside systemd nothing cleans it up, so every `--no-systemd` run and
    /// every test left one behind permanently.
    ///
    /// A spool that is still holding — undelivered records, or a count of
    /// records dropped for want of room — is left alone. That file is the only
    /// record that anything was lost, and deleting it would destroy precisely
    /// what the spool exists to make visible.
    ///
    /// The handle is dropped before the unlink so a spool that is used again
    /// reopens a file that exists, rather than writing into an unlinked inode
    /// nobody can read.
    pub fn discard(&mut self) {
        if self.holding() {
            return;
        }
        self.file = None;
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(
                path = %self.path.display(),
                error = %e,
                "an empty spool could not be removed"
            ),
        }
        self.bytes = 0;
    }

    /// Replaces the spool's contents with `rest`, which is always a suffix of
    /// what was just read out of it.
    pub fn keep(&mut self, rest: &str) -> std::io::Result<()> {
        let file = self.file()?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(rest.as_bytes())?;
        self.bytes = rest.len() as u64;
        Ok(())
    }
}

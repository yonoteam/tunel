//! The shim's on-disk backlog of records the control plane did not accept,
//! kept until they can be delivered.
//!
//! It is in the library rather than in the binary so the file's lifetime can be
//! tested directly. That lifetime is the subtle part: an empty spool file
//! should be removed, and a spool holding records or loss counts must be kept.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;

/// The spool is kept on disk rather than in memory. It covers the seconds a
/// control plane is restarting, and a file makes the backlog visible to an
/// operator inspecting the machine instead of hiding it in a process's heap.
pub struct Spool {
    path: PathBuf,
    max_bytes: u64,
    /// Opened on first use, so a resident whose control plane never becomes
    /// unreachable never creates a file.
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

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Records dropped because the spool was full. They are counted, not
    /// stored, so this count is the only record of them.
    pub fn dropped_records(&self) -> u64 {
        self.dropped_records
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// The ceiling, reported in the record the shim sends once a drain
    /// succeeds.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Clears the loss counters. Call it only after the loss has been reported
    /// to the control plane, because until then the counters are its only
    /// record.
    pub fn forget_losses(&mut self) {
        self.dropped_records = 0;
        self.dropped_bytes = 0;
    }

    /// The spool holds the resident's trace, including all harness output, so
    /// it is created owner-only, as the registry and the trace store are.
    fn file(&mut self) -> std::io::Result<&mut std::fs::File> {
        if self.file.is_none() {
            use std::os::unix::fs::OpenOptionsExt as _;
            // Truncated because a spool left by an earlier run of this model
            // belongs to a process that has exited, and replaying it would put
            // that run's records on this resident's trace.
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

    /// Appends one line, or counts it as lost.
    ///
    /// A full spool drops the *newest* record. The records already held are
    /// the start of the same outage and give the context the later ones
    /// continue from, so dropping from the front would leave a transcript that
    /// starts mid-sentence. Dropping the newest also needs no rewrite of a file
    /// already at its ceiling.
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

    /// Removes the file when it holds nothing.
    ///
    /// Called at shim exit. Under systemd the spool is on the unit's private
    /// tmpfs and is removed with it. Outside systemd nothing else removes it,
    /// so without this call every `--no-systemd` run and every test would leave
    /// one behind.
    ///
    /// A spool that is still holding undelivered records, or a count of
    /// records dropped because it was full, is left in place. That file is the
    /// only record of the loss.
    ///
    /// The handle is dropped before the unlink, so a spool used again reopens
    /// a file that exists instead of writing into an unlinked inode.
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

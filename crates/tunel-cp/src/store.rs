//! Append-only trace store: one JSONL file per channel, each line a `Frame`
//! whose body embeds the harness's own record verbatim.
//!
//! Frames are stored before they are delivered to the tunnel, so every frame
//! the phone has received is already on disk. Sequence numbers continue
//! across a restart, so the phone's scrollback remains valid after one.
//!
//! The converse does not hold: not every sequence in a channel was delivered.
//! `Outbox::append_silently` writes records the phone may fetch but was never
//! sent (an imported conversation held at a keyboard), so a sequence the phone
//! has not received does not mean a record was lost. An eviction produces the
//! same kind of missing range, so the store does not distinguish them.

use proto::frame::{Frame, MAX_FRAME_BYTES};
use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub struct TraceStore {
    next_seq: Mutex<HashMap<String, u64>>,
    /// The state the eviction thread shares, kept apart from the store so the
    /// thread holds no reference to the store. A store owning the thread and a
    /// thread owning the store would keep each other alive for the life of the
    /// process.
    channels: Arc<Channels>,
    /// The queue of files over their ceiling. `None` on an uncapped store,
    /// which spawns no thread.
    ///
    /// **Not behind a lock**, deliberately: every append on the delivery path
    /// sends on it, and a mutex here would make one resident's append wait for
    /// another's before a `send` that cannot block. Shutting the thread down is
    /// therefore a message ([`EvictJob::Close`]) rather than a dropped sender.
    evict: Option<Sender<EvictJob>>,
    /// The eviction thread, joined so the queue drains before process exit
    /// instead of being discarded.
    ///
    /// Held in a `Mutex<Option<_>>` rather than joined on drop, because nothing
    /// drops this store at shutdown: threads hold `Arc<Cp>` clones for the
    /// life of the process, so a join on the last drop would never run. The
    /// first [`TraceStore::close`] takes it, so a second call is a no-op rather
    /// than a second join.
    evictor: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// How many times a read of a channel's records has been entered on this
    /// store: every `range`, `range_page`, `seq_bounds` and `tail_page` call.
    ///
    /// A read that finds no current index for its channel parses the whole
    /// file, and a channel is bounded only by `cap_bytes` (tens of megabytes
    /// of conversation), so one call can cost work proportional to the
    /// conversation's length. The lifecycle paths (stop,
    /// resume, forget, handoff, a clean exit, a lost shim, a mark drain) each
    /// hold that model's stop gate, and a remote stop must never wait behind a
    /// scan, because it has to work when a harness is wedged.
    ///
    /// The absence of such a read cannot be observed from outside the store,
    /// and the deletion of a scanning function does not stop a later change
    /// from adding one back. `tests/trace_scan.rs` seeds a channel with several
    /// thousand records, drives each path that takes the gate, and asserts
    /// that this count does not change.
    ///
    /// Nothing in production reads
    /// it.
    #[cfg(feature = "testing")]
    range_reads: std::sync::atomic::AtomicU64,
    /// How many reads parsed a whole channel file because no index matched
    /// it. A test of the index compares this before and after a read to tell
    /// a read through the index from a scan, which return the same frames.
    #[cfg(feature = "testing")]
    full_scans: std::sync::atomic::AtomicU64,
    /// Channels whose every append is refused, for tests of a failed trace
    /// write. Placing a directory at the channel's path cannot simulate this
    /// once the file exists, and a channel written to before the test reaches
    /// the step under test always exists.
    #[cfg(feature = "testing")]
    failing_appends: Mutex<std::collections::HashSet<String>>,
    /// Runs inside a scan between reading the file and installing the index
    /// it built, where the scan holds no lock. A test appends from here to
    /// put a record in the file that the scan's read did not see.
    #[cfg(feature = "testing")]
    after_scan_read: Mutex<Option<ScanHook>>,
}

#[cfg(feature = "testing")]
type ScanHook = Box<dyn Fn(&TraceStore) + Send + Sync>;

/// A request to the eviction thread.
///
/// A job carries a **path**, not a channel name. `file_for` percent-encodes a
/// channel into a filename and nothing decodes it, so a caller that found the
/// file by listing the directory ([`TraceStore::prune_oversized`]) has a path
/// and no name.
enum EvictJob {
    /// Rewrite this file down to half the cap.
    Evict(PathBuf),
    /// Makes the thread return after every job queued ahead of this one. The
    /// sender stays alive afterwards. A later `send` fails, which `append`
    /// ignores.
    Close,
}

/// The default per-channel trace size on disk, used when the config names no
/// `trace_cap_bytes`.
///
/// **Chosen from a measurement.** A channel's first read after the daemon
/// starts, and its first after each eviction rewrites it, finds no offset
/// index: it reads the whole file, parses every line and builds the index on
/// the way. Every later `range`, `range_page`, `tail_page` and `seq_bounds`
/// seeks through the index and costs in proportion to what it returns. The
/// cap on the file therefore caps the server's cost of that first read, the
/// one a phone opening a stopped resident's history meets.
/// `range_page_cost_by_channel_size` in `tests/store.rs` is the benchmark. On
/// the development host, release profile, records averaging about 640 bytes,
/// the file already in page cache, median of three runs:
///
/// | channel | records | first page (a scan) | a later page | `seq_bounds` |
/// | --- | --- | --- | --- | --- |
/// | 64 MiB | 109,124 | 210 ms | 0.70 ms | 10 µs |
/// | 128 MiB | 218,067 | 342 ms | 0.71 ms | 10 µs |
/// | 256 MiB | 435,953 | 789 ms | 0.72 ms | 11 µs |
///
/// The page read right after a scan measured slower than the later ones and
/// grew with the file (8 ms at 64 MiB, 28 ms at 256 MiB), though it reads no
/// more of the file. Before the index every read cost a scan: on the same
/// host the same day, 217 ms at 64 MiB for `range_page` and 158 ms for
/// `seq_bounds`, and 675 ms and 575 ms at 256 MiB.
///
/// The scan is linear in the file size, and these times are a lower bound: a
/// file not in page cache adds the disk read. Memory decided the value, not
/// time. A scan collects every parsed record of the requested interval into
/// one `Vec<Frame>`, and the 256 MiB run peaked at about 900 MB resident to
/// answer a page of eighty frames, with and without the index. That is a
/// transient allocation in the daemon that also holds the registry and the
/// stop path, on a machine where `systemd-oomd` kills by memory pressure
/// across the whole user slice.
///
/// 64 MiB is the largest measured size at which that scan stays under a
/// quarter of a second and a quarter of a gigabyte. It is also far more trace
/// than a phone reads: a history reply carries at most `MAX_HISTORY_FRAMES`
/// frames, and the phone draws a bounded window of rows.
pub const DEFAULT_TRACE_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// The part of a store the eviction thread shares: the directory, the
/// per-channel cap, and one lock per channel.
///
/// The per-channel lock makes a rewrite safe against a concurrent append. An
/// eviction reads a channel's file, drops lines from the front and renames a
/// replacement over it. An append that had already opened the old file would
/// write into an unlinked inode, and its record would be lost with no error.
/// Both the eviction and the append take this lock, so only one of them has
/// the file open.
///
/// Deliberately **not** the store's `next_seq` mutex. That is a single lock
/// for every channel, so a rewrite under it would stall every other resident's
/// trace and the `control` channel, which carries `stop_ack`. A remote stop
/// has to work when a harness is wedged, so it must never wait for another
/// channel's file to be copied.
struct Channels {
    root: PathBuf,
    /// The file size past which an append queues an eviction. `u64::MAX`
    /// means uncapped, and then no eviction thread exists.
    cap_bytes: u64,
    /// Keyed by the channel's **file**, not its name: an eviction queued from a
    /// directory listing has only the path, and `file_for` is injective, so
    /// each channel name maps to exactly one key.
    ///
    /// Each lock guards that channel's [`OffsetIndex`] as well as its file, so
    /// the index is only ever read or changed by whoever may also be changing
    /// the file.
    locks: Mutex<HashMap<PathBuf, ChannelLock>>,
}

type ChannelLock = Arc<Mutex<Option<OffsetIndex>>>;

/// Where each record of one channel file starts, so a read can seek to the
/// records it wants instead of reading and parsing the whole file.
///
/// Valid only for the exact file it describes. `file` is checked against the
/// open file on every lookup, and any difference makes the read fall back to
/// a full scan that rebuilds the index. The explicit drops on eviction and
/// removal are therefore not what keeps a read correct: a file appended to by
/// another process, rewritten by a one-shot command or replaced behind this
/// store's back no longer matches its key.
struct OffsetIndex {
    file: FileKey,
    /// `(seq, byte offset of the line)` for every line that parses as a frame
    /// of this channel, in file order.
    lines: Vec<(u64, u64)>,
    /// Whether the sequences strictly increase in file order. Only then can a
    /// sequence be found by binary search and a read stop early, so a channel
    /// where they do not is always scanned. One writer per channel keeps them
    /// increasing; two processes appending to one channel need not.
    ordered: bool,
}

/// What identifies one version of one channel file. A channel file is only
/// ever appended to in place or replaced by a rename, so the same inode at the
/// same length holds the same bytes. The modification time guards the case of
/// a file deleted and recreated, which may reuse the inode number.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileKey {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileKey {
    fn of(md: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: md.dev(),
            ino: md.ino(),
            len: md.len(),
            mtime: (md.mtime(), md.mtime_nsec()),
        }
    }

    fn same_file(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
}

impl OffsetIndex {
    /// Indexes every line of `text`, which starts at byte `base` of the file.
    fn extend(&mut self, channel: &str, text: &str, base: u64) {
        for (at, f) in channel_lines(text, channel) {
            self.push(f.seq, base + at);
        }
    }

    fn push(&mut self, seq: u64, at: u64) {
        if self.lines.last().is_some_and(|&(last, _)| seq <= last) {
            self.ordered = false;
        }
        self.lines.push((seq, at));
    }

    /// The position of the first line whose sequence is at least `seq`.
    fn first_at(&self, seq: u64) -> usize {
        self.lines.partition_point(|&(s, _)| s < seq)
    }

    /// The bytes holding lines `start` up to `end` (exclusive), at most
    /// `limit` of them, as a half-open byte range.
    fn window(&self, start: usize, end: usize, limit: usize) -> (u64, u64) {
        let end = end.min(start.saturating_add(limit));
        if start >= end {
            return (0, 0);
        }
        let to = self.lines.get(end).map_or(self.file.len, |&(_, at)| at);
        (self.lines[start].1, to)
    }
}

/// Every line of `text` that parses as a frame of `channel`, with the byte
/// offset in `text` where the line starts. A line that does not parse, such
/// as one a killed writer left unfinished, is skipped.
fn channel_lines<'a>(text: &'a str, channel: &'a str) -> impl Iterator<Item = (u64, Frame)> + 'a {
    text.lines()
        .filter_map(move |line| {
            let at = (line.as_ptr() as usize - text.as_ptr() as usize) as u64;
            serde_json::from_str::<Frame>(line).ok().map(|f| (at, f))
        })
        // Defence in depth: if a bug in `file_for` let two channels share
        // a file, frames of the other channel are still not returned.
        .filter(move |(_, f)| f.channel == channel)
}

/// The frames of `channel` in `[from_seq, to_seq)` among the lines of `text`.
fn frames_in(text: &str, channel: &str, from_seq: u64, to_seq: u64) -> Vec<Frame> {
    channel_lines(text, channel)
        .map(|(_, f)| f)
        .filter(|f| f.seq >= from_seq && f.seq < to_seq)
        .collect()
}

/// A channel's file opened under its lock, with what its index could answer.
enum Opened<R> {
    Absent,
    /// The index matched the open file, and `R` is what it answered.
    Indexed(std::fs::File, R),
    /// No current, ordered index: the caller scans the file.
    Unindexed(std::fs::File),
}

/// Channel names arrive from the wire, so they are mapped to a filename
/// rather than interpreted as a path. The mapping must be injective: every
/// byte outside `[A-Za-z0-9_-]` is percent-encoded instead of collapsed to
/// `_`, so distinct channels (for example `trace/m1` and `trace_m1`) never map
/// to the same file.
fn file_for(root: &Path, channel: &str) -> PathBuf {
    let mut flat = String::with_capacity(channel.len());
    for b in channel.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            flat.push(b as char);
        } else {
            flat.push('%');
            flat.push_str(&hex::encode_upper([b]));
        }
    }
    root.join(format!("{flat}.jsonl"))
}

impl Channels {
    fn file_for(&self, channel: &str) -> PathBuf {
        file_for(&self.root, channel)
    }

    /// The lock for one channel, created on first use. Entries are never
    /// removed, so the map holds one per channel this store has written: one
    /// per resident plus `control`.
    fn lock_for(&self, channel: &str) -> ChannelLock {
        self.lock_for_file(&self.file_for(channel))
    }

    fn lock_for_file(&self, path: &Path) -> ChannelLock {
        let mut locks = self.locks.lock().expect("channel locks");
        locks.entry(path.to_path_buf()).or_default().clone()
    }

    /// Rewrites a channel's file with its oldest records dropped, until at
    /// most `target` bytes remain.
    ///
    /// The caller passes **half** the cap, not the cap. Evicting to the cap
    /// would put every subsequent append over it again, and the whole file
    /// would be copied on every record for the rest of the resident's life.
    /// Half leaves room for half a cap of appends before the next rewrite, so
    /// the amortised cost of a record is a constant multiple of its own size
    /// rather than the size of the file.
    ///
    /// The newest record is never dropped. A single record larger than
    /// `target` would otherwise empty the file and lose the record the caller
    /// just wrote. A file briefly over its cap is preferable to a silent loss,
    /// and the next append queues another eviction.
    ///
    /// Every kept line is written back newline-terminated, the same repair
    /// `seq_on_disk` makes: a resident killed mid-write leaves a last line with
    /// no newline, and an append to it would join two records into one
    /// unparseable line. A partial line kept by the eviction stays a separate
    /// unparseable line, which `range` skips.
    fn evict_to(&self, path: &Path, target: u64) -> anyhow::Result<()> {
        let lock = self.lock_for_file(path);
        let mut index = lock.lock().expect("channel lock");
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            // The channel was removed after the job was queued, which leaves
            // nothing to evict.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if text.len() as u64 <= target {
            return Ok(());
        }
        let lines: Vec<&str> = text.lines().collect();
        let mut kept: u64 = lines.iter().map(|l| l.len() as u64 + 1).sum();
        let mut start = 0usize;
        while start + 1 < lines.len() && kept > target {
            kept -= lines[start].len() as u64 + 1;
            start += 1;
        }
        let mut out = String::with_capacity(kept as usize);
        for line in &lines[start..] {
            out.push_str(line);
            out.push('\n');
        }
        // Renamed into place rather than truncated and refilled: a reader
        // opens the file by path on every call, so it reads either the whole
        // old file or the whole new one, never a half-written file.
        *index = None;
        crate::lockfile::write_replacing(path, &out)?;
        Ok(())
    }
}

impl TraceStore {
    /// Opens the store. Every channel appended to after opening is kept to
    /// `cap_bytes`.
    ///
    /// **Opening prunes nothing**, deliberately. Every one-shot
    /// `tunel-cp start/handoff/resume/stop/tail` uses this constructor as well
    /// as the daemon, and a rewrite from a one-shot process would race the
    /// daemon's appends: the per-channel lock that makes a rewrite safe is an
    /// in-process `Mutex`, so an append that had already opened the old inode
    /// would be lost with no error. A channel already over the cap when the
    /// store opens is reduced by [`TraceStore::prune_oversized`], which the
    /// daemon calls and a one-shot does not.
    ///
    /// The cap is per channel and applies to `control` as well as to every
    /// resident's trace. The control channel carries activity maps, cards and
    /// listings, so exempting it would leave one file unbounded.
    ///
    /// `u64::MAX` is uncapped: nothing is evicted and no thread runs.
    pub fn open(root: &Path, cap_bytes: u64) -> anyhow::Result<Self> {
        // The directory is created at mode 0700 rather than with
        // `create_dir_all` and the process umask (typically 0755) followed by
        // a chmod. Between those two steps other accounts on the host could
        // read the traces.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(root)?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(root)?;
        }
        #[cfg(unix)]
        {
            // An existing directory may have looser permissions from an older
            // install, so the mode is set again.
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let channels = Arc::new(Channels {
            root: root.to_path_buf(),
            cap_bytes,
            locks: Mutex::new(HashMap::new()),
        });
        let (evict, evictor) = if cap_bytes == u64::MAX {
            (None, None)
        } else {
            let (tx, rx) = std::sync::mpsc::channel::<EvictJob>();
            let channels = Arc::clone(&channels);
            let handle = std::thread::Builder::new()
                .name("trace-evict".to_string())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let path = match job {
                            EvictJob::Evict(path) => path,
                            // Every job queued before this one has run.
                            EvictJob::Close => return,
                        };
                        if let Err(e) = channels.evict_to(&path, channels.cap_bytes / 2) {
                            // The file stays over its cap until the next
                            // append queues another eviction. Nothing else is
                            // affected, and an oversized file is preferable to
                            // stopping the resident over it.
                            tracing::warn!(
                                path = %path.display(),
                                error = %e,
                                "a trace channel could not be evicted to its floor",
                            );
                        }
                    }
                })?;
            (Some(tx), Some(handle))
        };
        Ok(Self {
            next_seq: Mutex::new(HashMap::new()),
            channels,
            evict,
            evictor: Mutex::new(evictor),
            #[cfg(feature = "testing")]
            range_reads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            full_scans: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            failing_appends: Mutex::new(std::collections::HashSet::new()),
            #[cfg(feature = "testing")]
            after_scan_read: Mutex::new(None),
        })
    }

    /// Runs the queued evictions and joins the eviction thread.
    ///
    /// This function exists for restarts: a deploy can signal the daemon just after an
    /// append queued a rewrite of a channel over its cap. Without this call
    /// the process exits before the rewrite, and the file stays over the cap
    /// until the channel is appended to again, which never happens for a
    /// resident stopped by the same restart.
    ///
    /// Takes `&self` because nothing drops the store at shutdown: other
    /// threads hold `Arc<Cp>` clones, so the caller has only a shared
    /// reference. Idempotent, and safe to call while other threads still
    /// append: a `send` after this fails, and `append` ignores that.
    ///
    /// **The wait is one file read or rewrite per queued job.** The queue
    /// has no length bound: every append that finds its channel over the cap
    /// queues a job, so a channel appended to several times before the thread
    /// runs has several jobs. The first rewrites the file to half the cap, and
    /// a later job reads the file and returns when it is at or below half the
    /// cap. The `tunel-cp` unit sets no `TimeoutStopSec`, so systemd's default
    /// of 90 seconds bounds this wait.
    pub fn close(&self) {
        let handle = self.evictor.lock().expect("the eviction thread").take();
        let Some(handle) = handle else { return };
        if let Some(tx) = &self.evict {
            // A failed send means the thread has already returned, and the
            // join below returns at once.
            let _ = tx.send(EvictJob::Close);
        }
        let _ = handle.join();
    }

    /// Queues an eviction for every channel file already over the cap, on a
    /// store that has just been opened.
    ///
    /// **Called only by the daemon.** Every one-shot `tunel-cp` command also
    /// calls `TraceStore::open`, and a rewrite from one of those would race the
    /// running daemon's appends across processes, where the in-process
    /// per-channel lock does not apply (see [`TraceStore::open`]).
    ///
    /// This function exists for lowering `trace_cap_bytes` and restarting:
    /// without it a channel is reduced only when it is next appended to, so a
    /// stopped resident's oversized trace would stay oversized.
    ///
    /// The files are found by listing the directory, because the encoding
    /// `file_for` applies to a channel name has no inverse. A file is taken
    /// only if `file_for` could have produced its name: `.jsonl`, and a stem of
    /// only the characters that encoding emits. Every other file in the
    /// directory (the nonce log, a launcher's prompt file, a half-written
    /// temporary) is left alone.
    pub fn prune_oversized(&self) -> anyhow::Result<()> {
        let Some(tx) = &self.evict else { return Ok(()) };
        for entry in std::fs::read_dir(&self.channels.root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem.is_empty()
                || !stem
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'%')
            {
                continue;
            }
            let Ok(md) = entry.metadata() else { continue };
            if md.is_file() && md.len() > self.channels.cap_bytes {
                let _ = tx.send(EvictJob::Evict(path));
            }
        }
        Ok(())
    }

    /// The number of reads of a channel's records since the store was opened:
    /// every `range`, `range_page`, `seq_bounds` and `tail_page` call, whether
    /// or not it found an index. The `range_reads` field says how a test uses
    /// it.
    #[cfg(feature = "testing")]
    pub fn range_reads(&self) -> u64 {
        self.range_reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The number of reads that parsed a whole channel file. The `full_scans`
    /// field says how a test uses it.
    #[cfg(feature = "testing")]
    pub fn full_scans(&self) -> u64 {
        self.full_scans.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sets the hook a scan runs between its read and its index install. The
    /// `after_scan_read` field says what it is for.
    #[cfg(feature = "testing")]
    pub fn after_scan_read_for_test(&self, hook: impl Fn(&TraceStore) + Send + Sync + 'static) {
        *self.after_scan_read.lock().expect("scan hook") = Some(Box::new(hook));
    }

    /// Makes every later append to `channel` fail, as a full or broken disk
    /// would.
    #[cfg(feature = "testing")]
    pub fn fail_appends_for_test(&self, channel: &str) {
        self.failing_appends
            .lock()
            .expect("failing appends")
            .insert(channel.to_owned());
    }

    fn file_for(&self, channel: &str) -> PathBuf {
        self.channels.file_for(channel)
    }

    fn seq_on_disk(&self, channel: &str) -> anyhow::Result<u64> {
        let path = self.file_for(channel);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };

        // Residents are routinely stopped with SIGKILL, so a write can be
        // interrupted after some bytes are written but before the trailing
        // newline. The file's last line is then a partial JSON fragment, an
        // expected state rather than corruption. The newline is added the
        // first time this channel's sequence is read from disk, before a
        // further append can join the same line into one unparseable line
        // that this scan and `range()` would both skip.
        if !text.is_empty() && !text.ends_with('\n') {
            let mut fh = std::fs::OpenOptions::new().append(true).open(&path)?;
            fh.write_all(b"\n")?;
        }

        let mut last = 0;
        for line in text.lines() {
            if let Ok(f) = serde_json::from_str::<Frame>(line) {
                last = last.max(f.seq);
            }
        }
        Ok(last)
    }

    /// **Lock order: the channel's lock, then `next_seq`, never the reverse.**
    /// An append waiting for an eviction of its own channel must not hold the
    /// `next_seq` mutex every other channel's append needs. Otherwise a rewrite
    /// of one resident's trace would stall every channel, `control` included.
    ///
    /// The channel's index, if it describes the file as it was just before
    /// the write, is extended by the new line. Otherwise it is dropped, and
    /// the next read rebuilds it.
    pub fn append(&self, mut frame: Frame) -> anyhow::Result<Frame> {
        #[cfg(feature = "testing")]
        if self
            .failing_appends
            .lock()
            .expect("failing appends")
            .contains(&frame.channel)
        {
            anyhow::bail!("append to {} refused by a test", frame.channel);
        }
        let channel_lock = self.channels.lock_for(&frame.channel);
        let mut slot = channel_lock.lock().expect("channel lock");
        let mut next = self.next_seq.lock().expect("store lock");
        let seq = match next.get(&frame.channel) {
            Some(n) => *n,
            None => self.seq_on_disk(&frame.channel)? + 1,
        };
        frame.seq = seq;

        let mut fh = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file_for(&frame.channel))?;
        let line = serde_json::to_string(&frame)?;
        let before = fh.metadata().ok().as_ref().map(FileKey::of);
        // Taken before the write, so a write that fails part-way leaves no
        // index behind that misses the bytes it did write.
        let index = slot.take();
        writeln!(fh, "{line}")?;
        let after = fh.metadata().ok().as_ref().map(FileKey::of);
        if let (Some(mut index), Some(before), Some(after)) = (index, before, after) {
            // The length check catches another process appending between the
            // two `metadata` calls, which would put this line elsewhere.
            if index.file == before
                && after.same_file(&before)
                && after.len == before.len + line.len() as u64 + 1
            {
                index.push(seq, before.len);
                index.file = after;
                *slot = Some(index);
            }
        }

        // The sequence advances only after the frame is written. If the write
        // above fails, `next` is unchanged and the next attempt reuses the
        // sequence number. A skipped number would leave a gap that the PWA's
        // "events while disconnected" marker reports as a lost frame.
        next.insert(frame.channel.clone(), seq + 1);
        drop(next);

        // The size is checked after the write and the rewrite is queued to the
        // eviction thread, never done here: an append is on the delivery path
        // and must not wait for a whole file to be copied. Until the thread
        // runs the job, the channel is over its cap, so the cap is not a hard
        // limit.
        if let Some(tx) = &self.evict {
            if self.disk_bytes(&frame.channel) > self.channels.cap_bytes {
                // A send fails only after `close`, while the process is
                // exiting. The file then stays over its cap, which no reader
                // depends on.
                let _ = tx.send(EvictJob::Evict(self.file_for(&frame.channel)));
            }
        }
        Ok(frame)
    }

    /// The frames with `from_seq <= seq < to_seq`, the interval the tunnel's
    /// `RangeRequest` uses.
    pub fn range(&self, channel: &str, from_seq: u64, to_seq: u64) -> anyhow::Result<Vec<Frame>> {
        self.records(channel, from_seq, to_seq, usize::MAX)
    }

    /// `range`, except that a read through the index stops after `limit`
    /// records. A scan returns every record of the interval regardless.
    fn records(
        &self,
        channel: &str,
        from_seq: u64,
        to_seq: u64,
        limit: usize,
    ) -> anyhow::Result<Vec<Frame>> {
        let opened = self.open_indexed(channel, |index| {
            index.window(index.first_at(from_seq), index.first_at(to_seq), limit)
        })?;
        match opened {
            Opened::Absent => Ok(vec![]),
            Opened::Indexed(file, window) => read_window(&file, window, channel, from_seq, to_seq),
            Opened::Unindexed(file) => self.scan(channel, &file, from_seq, to_seq),
        }
    }

    /// Opens a channel's file under its lock and, when the channel's index
    /// describes exactly that file and its sequences are ordered, lets `ask`
    /// answer from the index.
    ///
    /// The lock covers the open and the lookup, so the index consulted is the
    /// one for the file opened. It is not held while the file is read. The
    /// bytes an index points at never change: an append writes after them
    /// and an eviction writes a new file, and the open file keeps the inode
    /// it was opened on.
    fn open_indexed<R>(
        &self,
        channel: &str,
        ask: impl FnOnce(&OffsetIndex) -> R,
    ) -> anyhow::Result<Opened<R>> {
        #[cfg(feature = "testing")]
        self.range_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = self.file_for(channel);
        // Checked before taking the lock, so a request naming a channel that
        // was never written adds no entry to the lock map.
        match std::fs::metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Opened::Absent),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let lock = self.channels.lock_for_file(&path);
        let slot = lock.lock().expect("channel lock");
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Opened::Absent),
            Err(e) => return Err(e.into()),
        };
        let key = FileKey::of(&file.metadata()?);
        Ok(match slot.as_ref() {
            Some(index) if index.ordered && index.file == key => Opened::Indexed(file, ask(index)),
            _ => Opened::Unindexed(file),
        })
    }

    /// Reads and parses the whole file, as every read did before the index,
    /// and builds the channel's index on the way.
    ///
    /// The scan runs without the channel lock, so an append to a busy channel
    /// never waits for a whole file to be parsed. A last line with no newline
    /// may be a record being written at that moment, so it is left out of the
    /// index here, and the lines from its start onwards are indexed again
    /// under the lock, when no append is in progress.
    fn scan(
        &self,
        channel: &str,
        file: &std::fs::File,
        from_seq: u64,
        to_seq: u64,
    ) -> anyhow::Result<Vec<Frame>> {
        #[cfg(feature = "testing")]
        self.full_scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut text = String::new();
        let mut reader = file;
        reader.read_to_string(&mut text)?;
        #[cfg(feature = "testing")]
        if let Some(hook) = self.after_scan_read.lock().expect("scan hook").as_ref() {
            hook(self);
        }
        let settled = text.rfind('\n').map_or(0, |i| i + 1) as u64;
        let mut index = OffsetIndex {
            // Replaced by `install`, which takes the key under the lock.
            file: FileKey::of(&file.metadata()?),
            lines: Vec::new(),
            ordered: true,
        };
        let mut frames = Vec::new();
        for (at, f) in channel_lines(&text, channel) {
            if at < settled {
                index.push(f.seq, at);
            }
            if f.seq >= from_seq && f.seq < to_seq {
                frames.push(f);
            }
        }
        // The frames are already read; failing to keep an index for next
        // time is not a reason to fail this read.
        let _ = self.install(channel, file, index, settled);
        Ok(frames)
    }

    /// Completes an index built by `scan` from `settled` to the end of the
    /// file and keeps it, if the channel's path still names the file that
    /// was scanned. A file replaced by an eviction or removed meanwhile gets
    /// no index, and the next read scans again.
    fn install(
        &self,
        channel: &str,
        file: &std::fs::File,
        mut index: OffsetIndex,
        settled: u64,
    ) -> anyhow::Result<()> {
        let path = self.file_for(channel);
        let lock = self.channels.lock_for_file(&path);
        let mut slot = lock.lock().expect("channel lock");
        let now = FileKey::of(&file.metadata()?);
        let named = FileKey::of(&std::fs::metadata(&path)?);
        if !now.same_file(&named) || now.len < settled {
            return Ok(());
        }
        let rest = read_span(file, settled, now.len)?;
        index.extend(channel, &rest, settled);
        index.file = now;
        *slot = Some(index);
        Ok(())
    }

    /// One page of `[from_seq, to_seq)`: the leading pieces of that interval
    /// that fit within both `max_frames` and `max_bytes` of serialized JSON,
    /// starting inside the record at `from_seq` at piece `from_part`.
    ///
    /// A frame count alone does not bound the reply's size. A trace record is
    /// whatever the harness wrote, and the encrypted transport to the phone
    /// refuses a message over 64 KiB, failing the session and closing the
    /// WebSocket. A reply of few but large frames would disconnect the phone on
    /// every request. A caller walks a long range by requesting again from one
    /// past the last seq it received, or, when the page ended inside a record
    /// cut into pieces, from the same seq at one past the last part it
    /// received. Without that second resume point, a page boundary inside a
    /// chunked record would either skip the rest of the record or request the
    /// delivered piece again in an endless loop.
    pub fn range_page(
        &self,
        channel: &str,
        from_seq: u64,
        to_seq: u64,
        from_part: u32,
        max_frames: usize,
        max_bytes: usize,
    ) -> anyhow::Result<Vec<Frame>> {
        // A page holds at most `max_frames` pieces, and every record gives at
        // least one, except the record at `from_seq` when `from_part` skips
        // all of its pieces. One record more than the frame limit is
        // therefore always enough to fill the page.
        Ok(page(
            self.records(channel, from_seq, to_seq, max_frames.saturating_add(1))?,
            from_seq,
            from_part,
            max_frames,
            max_bytes,
        ))
    }

    /// The lowest and highest sequence the store holds for a channel, or
    /// `None` when it holds nothing.
    ///
    /// A caller must not treat `None` as `Some((0, 0))`: a gap announced to
    /// the phone for records that were never written can never be filled,
    /// because no range request returns them.
    ///
    /// The low bound is read rather than assumed to be 1. Sequences are
    /// per channel and continue across a restart, but eviction drops a
    /// channel's oldest records, so the file need not begin at its first
    /// record.
    ///
    /// Answered from the index without reading the file when there is one.
    pub fn seq_bounds(&self, channel: &str) -> anyhow::Result<Option<(u64, u64)>> {
        // `u64::MAX` is excluded, as it is from `range(channel, 0, u64::MAX)`.
        let opened = self.open_indexed(channel, |index| {
            let end = index.first_at(u64::MAX);
            index.lines[..end]
                .first()
                .zip(index.lines[..end].last())
                .map(|(&(lo, _), &(hi, _))| (lo, hi))
        })?;
        let file = match opened {
            Opened::Absent => return Ok(None),
            Opened::Indexed(_, bounds) => return Ok(bounds),
            Opened::Unindexed(file) => file,
        };
        let frames = self.scan(channel, &file, 0, u64::MAX)?;
        let lo = frames.iter().map(|f| f.seq).min();
        let hi = frames.iter().map(|f| f.seq).max();
        Ok(lo.zip(hi))
    }

    /// The newest `tail` records with `seq > after_seq`, oldest first, bounded
    /// by the same `max_frames`/`max_bytes` page limits `range_page` uses.
    ///
    /// The tail counts *distinct sequences*, not frames. A record above the
    /// frame size limit is returned as several pieces sharing its sequence, so
    /// counting frames could split the oldest record: the phone would hold
    /// pieces it can never rejoin and would render the record blank, with
    /// nothing in the trace marking it incomplete. Selecting sequences first
    /// and expanding them to pieces puts each record wholly inside or wholly
    /// outside the tail.
    ///
    /// The page bounds apply as for `range_page`: a page can end inside a
    /// record and the caller resumes at `(seq, part)`.
    pub fn tail_page(
        &self,
        channel: &str,
        after_seq: u64,
        tail: usize,
        max_frames: usize,
        max_bytes: usize,
    ) -> anyhow::Result<Vec<Frame>> {
        if tail == 0 {
            return Ok(vec![]);
        }
        let from_seq = after_seq.saturating_add(1);
        let opened = self.open_indexed(channel, |index| {
            let end = index.first_at(u64::MAX);
            let start = index.first_at(from_seq).max(end.saturating_sub(tail));
            let first = index.lines[..end].get(start).map(|&(seq, _)| seq);
            // As in `range_page`: the tail is entered at piece 0, so every
            // record gives at least one piece and `max_frames` records fill
            // the page.
            (first, index.window(start, end, max_frames))
        })?;
        let file = match opened {
            Opened::Absent | Opened::Indexed(_, (None, _)) => return Ok(vec![]),
            Opened::Indexed(file, (Some(first), window)) => {
                let frames = read_window(&file, window, channel, first, u64::MAX)?;
                return Ok(page(frames, first, 0, max_frames, max_bytes));
            }
            Opened::Unindexed(file) => file,
        };
        let frames = self.scan(channel, &file, from_seq, u64::MAX)?;
        let mut seqs: Vec<u64> = frames.iter().map(|f| f.seq).collect();
        seqs.sort_unstable();
        seqs.dedup();
        let Some(first) = seqs.get(seqs.len().saturating_sub(tail)).copied() else {
            return Ok(vec![]);
        };
        let kept: Vec<Frame> = frames.into_iter().filter(|f| f.seq >= first).collect();
        // `from_part` is 0: a tail is entered at the start of its oldest
        // record, never part-way into one.
        Ok(page(kept, first, 0, max_frames, max_bytes))
    }

    /// The on-disk path of a channel's file, for a reader that follows a
    /// channel incrementally (seeking to a remembered offset and reading only
    /// what was appended since) instead of calling `range`. `Cp::tail` is
    /// that reader.
    pub fn channel_path(&self, channel: &str) -> PathBuf {
        self.file_for(channel)
    }

    pub fn disk_bytes(&self, channel: &str) -> u64 {
        std::fs::metadata(self.file_for(channel))
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Deletes a channel's file. A file already absent is success, because
    /// the caller needs the trace gone, not proof that this call removed it.
    ///
    /// The path comes from `file_for`, as every path in this module does. A
    /// second implementation of the channel-to-filename encoding could
    /// disagree with the first and delete a different file.
    pub fn remove_channel(&self, channel: &str) -> anyhow::Result<()> {
        // Under the channel's lock, so an eviction in progress cannot rename
        // its rewritten copy into place after the removal and restore a trace
        // the operator asked to forget.
        let lock = self.channels.lock_for(channel);
        let mut slot = lock.lock().expect("channel lock");
        *slot = None;
        match std::fs::remove_file(self.file_for(channel)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow::Error::from(e)),
        }
    }
}

/// The bytes `[from, to)` of `file`, which an index places on line boundaries.
fn read_span(file: &std::fs::File, from: u64, to: u64) -> anyhow::Result<String> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(from))?;
    let mut text = String::new();
    reader.take(to - from).read_to_string(&mut text)?;
    Ok(text)
}

/// The frames of `[from_seq, to_seq)` in the byte window an index chose.
fn read_window(
    file: &std::fs::File,
    (from, to): (u64, u64),
    channel: &str,
    from_seq: u64,
    to_seq: u64,
) -> anyhow::Result<Vec<Frame>> {
    if from >= to {
        return Ok(vec![]);
    }
    Ok(frames_in(
        &read_span(file, from, to)?,
        channel,
        from_seq,
        to_seq,
    ))
}

/// The largest serialized frame delivered, below the tunnel's per-frame limit
/// to leave room for the envelope. It is a property of one frame, not of a
/// page or a connection, so it is defined beside the splitting code. Both
/// `Cp::publish` (the live path) and `page` (the history path) cut a record
/// into pieces at this size, so the pieces (count, `part` numbering, bytes)
/// are identical whichever path delivers them. `page`'s `max_bytes` is a
/// different quantity, the budget of one history reply, and must not be used
/// here: passing one parameter for both once cut a chunked record differently
/// depending on the path that delivered it.
pub const MAX_DELIVER_BYTES: usize = MAX_FRAME_BYTES - 1024;

/// The leading page of `frames`, counted in pieces rather than whole records
/// so a page boundary can fall inside a chunked record. A pure function, so
/// the property the phone depends on (pages that cover the range with no gap
/// and no repeat) is testable without a store.
///
/// `from_part` applies only to a frame whose `seq` is `from_seq`, and every
/// later record starts at its first piece. `frames` is a `range` result, so
/// its first element can have a `seq` above `from_seq` (never below) when the
/// record at `from_seq` is absent: a gap on disk, or a `from_seq` that was
/// never written. Applying `from_part` to that first record would drop its
/// leading pieces.
///
/// `max_bytes` bounds only the *page*, the budget of one history reply,
/// set well below the Noise message limit. It does not decide where a record
/// is cut into pieces: that size is `MAX_DELIVER_BYTES`, shared with the live
/// path, so the page budget changes how many pieces a page holds and never
/// what the pieces are.
fn page(
    frames: Vec<Frame>,
    from_seq: u64,
    from_part: u32,
    max_frames: usize,
    max_bytes: usize,
) -> Vec<Frame> {
    let mut out: Vec<Frame> = Vec::new();
    let mut bytes = 0usize;
    let mut skip = from_part;
    for frame in frames {
        if frame.seq != from_seq {
            skip = 0;
        }
        // The serialized size, measured rather than estimated: a body is
        // arbitrary JSON and its escaped length cannot be computed more
        // cheaply.
        let size = serde_json::to_string(&frame)
            .map(|s| s.len())
            .unwrap_or(usize::MAX);
        let pieces = if size > MAX_CHUNKED_BYTES {
            vec![oversize_marker(&frame, size)]
        } else {
            split_record(&frame, MAX_DELIVER_BYTES)
        };
        for p in pieces.into_iter().skip(std::mem::take(&mut skip) as usize) {
            if out.len() >= max_frames {
                return out;
            }
            let size = serde_json::to_string(&p)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if bytes + size > max_bytes {
                if out.is_empty() {
                    // A piece near `MAX_DELIVER_BYTES` routinely exceeds a
                    // history page's smaller budget, because the two limits
                    // are independent. The page still carries that one
                    // piece: an empty page would leave the caller requesting
                    // the same position forever.
                    out.push(p);
                }
                return out;
            }
            bytes += size;
            out.push(p);
        }
    }
    out
}

/// A frame sent in place of a record too large to deliver, at the record's
/// sequence number.
///
/// Both delivery paths use it, the live delivery in `Cp::publish` and a page
/// of replayed history, so the phone receives the same frame at that sequence
/// either way.
///
/// Built from the frame's identity fields (channel, model, sequence, time,
/// kind) plus a body of fixed shape. None of the record's content is copied,
/// so the marker's size depends only on the identity fields and a byte count:
/// a two-megabyte record and a sixty-kilobyte one both produce a few hundred
/// bytes. The identity fields are set by this daemon (`trace/<model id>` and a
/// fixed kind), which keeps them short.
///
/// `blob_ref` is deliberately empty: nothing reads it, and no fetch for the
/// record exists for it to point to. The body's text says the record is kept
/// on the server.
pub fn oversize_marker(frame: &Frame, size: usize) -> Frame {
    Frame {
        v: frame.v,
        channel: frame.channel.clone(),
        model_id: frame.model_id.clone(),
        seq: frame.seq,
        ts: frame.ts,
        kind: frame.kind.clone(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({
            "text": format!(
                "this record is {size} bytes, too large to send to the phone in one piece; \
                 it is unchanged in the trace on the server"
            ),
            "omitted_bytes": size,
        })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The largest record delivered in pieces. A larger record is replaced by
/// [`oversize_marker`]: this size is already about nineteen frames to
/// reassemble on a phone, and nobody reads a larger record there.
pub const MAX_CHUNKED_BYTES: usize = 1024 * 1024;

/// Splits a record too large for one frame into pieces of at most
/// `max_bytes` serialized, or returns the frame unchanged when it fits.
///
/// Every piece keeps the record's sequence, because the store holds one record
/// at one sequence, and pieces are distinguished by `part`. The payload is the
/// record's serialized body, cut at **character** boundaries: a body is
/// arbitrary JSON, and a cut inside a multi-byte character would produce
/// pieces that do not parse even when rejoined.
///
/// Each cut is chosen by measuring the piece it produces, not by estimating
/// from a byte count: the chunk is carried as a JSON string, so a `"` or `\`
/// inside it costs two bytes once escaped, and a raw-byte budget overruns
/// `max_bytes` on the slices that contain one. In practice those are the first
/// and last, where the body's own `{"..."}` structure is.
pub fn split_record(frame: &Frame, max_bytes: usize) -> Vec<Frame> {
    if serde_json::to_string(frame)
        .map(|s| s.len())
        .unwrap_or(usize::MAX)
        <= max_bytes
    {
        return vec![frame.clone()];
    }
    let body = match &frame.body {
        Some(b) => b.to_string(),
        None => return vec![frame.clone()],
    };

    let mut slices: Vec<&str> = Vec::new();
    let mut rest = body.as_str();
    while !rest.is_empty() {
        let cut = largest_fitting_prefix(frame, rest, max_bytes);
        slices.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    let n = slices.len() as u32;
    slices
        .into_iter()
        .enumerate()
        .map(|(i, s)| piece(frame, s, i as u32, n))
        .collect()
}

/// The length of the longest prefix of `rest`, cut at a character boundary,
/// whose piece serializes to at most `max_bytes`.
///
/// Measured with `part` and `parts` at `u32::MAX` (ten digits), not the real
/// values: those are not known until every slice of the record has been cut,
/// and no real value is wider, so a finished piece is never larger than the
/// size checked here.
///
/// A piece's size grows with its slice, so the fit test is `true` up to some
/// prefix length and `false` after it. A binary search over the valid cut
/// points finds that boundary in a bounded number of steps, unlike a
/// shrink-until-it-fits loop.
fn largest_fitting_prefix(frame: &Frame, rest: &str, max_bytes: usize) -> usize {
    let fits = |cut: usize| -> bool {
        serde_json::to_string(&piece(frame, &rest[..cut], u32::MAX, u32::MAX))
            .map(|s| s.len() <= max_bytes)
            .unwrap_or(false)
    };

    let boundaries: Vec<usize> = rest
        .char_indices()
        .skip(1)
        .map(|(i, _)| i)
        .chain(std::iter::once(rest.len()))
        .collect();

    let first = boundaries[0];
    if !fits(first) {
        // A single character wider than the budget has no valid cut. The
        // budget is kilobytes and a fully escaped character is a few bytes, so
        // this does not occur in practice. Taking the character whole keeps
        // `split_record`'s loop advancing.
        return first;
    }

    let (mut lo, mut hi) = (0usize, boundaries.len() - 1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(boundaries[mid]) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    boundaries[lo]
}

fn piece(frame: &Frame, chunk: &str, part: u32, parts: u32) -> Frame {
    Frame {
        body: Some(serde_json::json!({ "chunk": chunk })),
        part: Some(part),
        parts: Some(parts),
        blob_ref: None,
        ..frame.clone()
    }
}

/// The body the pieces were cut from, or `None` if they do not rejoin into
/// valid JSON. Defined beside `split_record` so the pair can be tested as
/// inverses. The app has its own implementation of the same rule.
pub fn joined_body(pieces: &[Frame]) -> Option<serde_json::Value> {
    let mut text = String::new();
    for p in pieces {
        text.push_str(p.body.as_ref()?.get("chunk")?.as_str()?);
    }
    serde_json::from_str(&text).ok()
}

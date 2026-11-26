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
//! same kind of missing range, and both reach the app as the same gap marker,
//! so the store does not distinguish them.

use proto::frame::{Frame, MAX_FRAME_BYTES};
use std::collections::HashMap;
use std::io::Write as _;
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
    /// How many times [`TraceStore::range`] has been entered on this store.
    ///
    /// `range` reads a channel's whole file, and a channel is bounded only by
    /// `cap_bytes` (tens of megabytes of conversation), so one call costs work
    /// proportional to the conversation's length. The lifecycle paths (stop,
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
    /// Compiled only with the `testing` feature. Nothing in production reads
    /// it.
    #[cfg(feature = "testing")]
    range_reads: std::sync::atomic::AtomicU64,
    /// Channels whose every append is refused, for tests of a failed trace
    /// write. Placing a directory at the channel's path cannot simulate this
    /// once the file exists, and a channel written to before the test reaches
    /// the step under test always exists.
    #[cfg(feature = "testing")]
    failing_appends: Mutex<std::collections::HashSet<String>>,
}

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
/// **Chosen from a measurement.** Every read of a channel goes through
/// `range`, which reads the whole file and parses every line. `range_page`,
/// `tail_page` and `seq_bounds` are each one filter over one `range`, and
/// `seq_bounds` is `range(channel, 0, u64::MAX)`. A page of a hundred records
/// therefore costs as much as the entire channel, and the cap on the file also
/// caps the server's cost of one history request from a phone.
/// `range_page_cost_by_channel_size` in `tests/store.rs` is the benchmark. On
/// the development host, release profile, records averaging about 640 bytes,
/// the file already in page cache:
///
/// | channel | records | `range_page` | `seq_bounds` |
/// | --- | --- | --- | --- |
/// | 64 MiB | 109,124 | 179 ms | 122 ms |
/// | 128 MiB | 218,067 | 293 ms | 267 ms |
/// | 256 MiB | 435,953 | 536 ms | 448 ms |
///
/// The cost is linear in the file size, as `range` reads the whole file, and
/// these times are a lower bound: a file not in page cache adds the disk read.
/// Memory decided the value, not time. `range` collects every parsed record
/// of the channel into one `Vec<Frame>`, and the 256 MiB run peaked at 898 MB
/// resident to answer a page of eighty frames. That is a transient allocation
/// per request in the daemon that also holds the registry and the stop path,
/// on a machine where `systemd-oomd` kills by memory pressure across the whole
/// user slice.
///
/// 64 MiB is the largest measured size at which one history page stays under
/// a fifth of a second and a quarter of a gigabyte. It is also far more trace
/// than a phone reads: `MAX_HISTORY_FRAMES` is 512 and the app's per-channel
/// cache holds 512 records, so a full channel is about two hundred times what
/// the screen holds.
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
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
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
    fn lock_for(&self, channel: &str) -> Arc<Mutex<()>> {
        self.lock_for_file(&self.file_for(channel))
    }

    fn lock_for_file(&self, path: &Path) -> Arc<Mutex<()>> {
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
        let _held = lock.lock().expect("channel lock");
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
        // Renamed into place rather than truncated and refilled: `range` opens
        // the file by path on every call, so a reader reads either the whole
        // old file or the whole new one, never a half-written file.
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
            failing_appends: Mutex::new(std::collections::HashSet::new()),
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

    /// The number of whole-channel reads since the store was opened: every
    /// [`TraceStore::range`] call, which includes every `range_page`,
    /// `seq_bounds` and `tail_page` call. The `range_reads` field says how a
    /// test uses it.
    #[cfg(feature = "testing")]
    pub fn range_reads(&self) -> u64 {
        self.range_reads.load(std::sync::atomic::Ordering::Relaxed)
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

    /// Appends a frame, and queues an eviction if the channel is then over
    /// its cap.
    ///
    /// **Lock order: the channel's lock, then `next_seq`, never the reverse.**
    /// An append waiting for an eviction of its own channel must not hold the
    /// `next_seq` mutex every other channel's append needs. Otherwise a rewrite
    /// of one resident's trace would stall every channel, `control` included.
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
        let _held = channel_lock.lock().expect("channel lock");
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
        writeln!(fh, "{}", serde_json::to_string(&frame)?)?;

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
        // Counted on entry rather than on success: a call that read the whole
        // file and then failed still spent the time this count measures.
        // Counted here rather than in `range_page`, `seq_bounds` and
        // `tail_page`, so a new caller of `range` is counted too.
        #[cfg(feature = "testing")]
        self.range_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let text = match std::fs::read_to_string(self.file_for(channel)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        Ok(text
            .lines()
            .filter_map(|l| serde_json::from_str::<Frame>(l).ok())
            // Defence in depth: if a bug in `file_for` let two channels share
            // a file, frames of the other channel are still not returned.
            .filter(|f| f.channel == channel && f.seq >= from_seq && f.seq < to_seq)
            .collect())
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
        Ok(page(
            self.range(channel, from_seq, to_seq)?,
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
    pub fn seq_bounds(&self, channel: &str) -> anyhow::Result<Option<(u64, u64)>> {
        let frames = self.range(channel, 0, u64::MAX)?;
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
        let frames = self.range(channel, after_seq.saturating_add(1), u64::MAX)?;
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
    /// what was appended since) instead of calling `range`, which reads the
    /// whole file on every call. `Cp::tail` is that reader.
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
        let _held = lock.lock().expect("channel lock");
        match std::fs::remove_file(self.file_for(channel)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow::Error::from(e)),
        }
    }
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
        // Only the record at `from_seq` starts at `from_part`. `skip` is
        // reset to 0 for every other record.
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

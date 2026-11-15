//! Append-only trace store: one JSONL file per channel, each line a `Frame`
//! whose body embeds the harness's own record verbatim.
//!
//! Frames are stored before being delivered to the tunnel, so anything the
//! phone has seen is already on disk. Sequence numbers continue across a
//! restart, which is what makes the phone's scrollback survive one.
//!
//! The converse does not hold, and a reader must not assume it: not every
//! sequence in a channel was delivered. `Outbox::append_silently` writes
//! records the phone may fetch but was never sent — an imported conversation
//! held at a keyboard — so a sequence the phone has not seen is not evidence
//! that anything was lost. That is the same shape as an eviction, and it
//! reaches the app as the same gap marker, which is why nothing here needs to
//! tell the two apart.

use proto::frame::{Frame, MAX_FRAME_BYTES};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub struct TraceStore {
    next_seq: Mutex<HashMap<String, u64>>,
    /// Everything the eviction thread needs and nothing else, so the thread
    /// can hold it without holding the store — a store that owned the thread
    /// and a thread that owned the store would keep each other alive for the
    /// life of the process.
    channels: Arc<Channels>,
    /// Where a file that is over its ceiling is queued. `None` on an uncapped
    /// store, which spawns no thread at all.
    ///
    /// **Not behind a lock**, deliberately: every append on the delivery path
    /// goes through it, and a mutex here would put one resident's trace behind
    /// another's on the way to a `send` that cannot block. Shutting the thread
    /// down is therefore a message ([`EvictJob::Close`]) rather than a dropped
    /// sender.
    evict: Option<Sender<EvictJob>>,
    /// The eviction thread, so a caller can wait for the queue to drain
    /// instead of losing it to process exit.
    ///
    /// Held in a `Mutex<Option<_>>` rather than owned by `close`, because
    /// nothing drops this store at shutdown: threads hold `Arc<Cp>` clones for
    /// the life of the process, so a drain that waited for the last one would
    /// wait for ever. Taken by the first [`TraceStore::close`], so a second
    /// call is a no-op rather than a second join.
    evictor: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// How many times [`TraceStore::range`] has been entered on this store.
    ///
    /// `range` reads a channel's whole file, and a channel is bounded only by
    /// `cap_bytes` — tens of megabytes of conversation — so one call is work
    /// proportional to the length of the conversation. The lifecycle
    /// paths — stop, resume, forget, handoff, a clean exit, a lost shim, a
    /// mark drain — each hold that model's stop gate, and a remote stop must
    /// never queue behind a scan: it is the one thing that has to work when a
    /// harness is wedged.
    ///
    /// The absence of such a read cannot be asserted from the outside, and
    /// "the function that scanned was deleted" is a fact about today's code
    /// rather than a property the tree keeps. This counter makes it a
    /// property: `tests/trace_scan.rs` seeds a channel with several thousand
    /// records, drives each path that takes the gate, and asserts the count
    /// never moved.
    ///
    /// Behind the `testing` feature because it exists only to be asserted on;
    /// nothing in production reads it.
    #[cfg(feature = "testing")]
    range_reads: std::sync::atomic::AtomicU64,
}

/// What the eviction thread is asked to do.
///
/// The work carries a **path**, not a channel name. `file_for` percent-encodes
/// a channel into a filename and nothing decodes it back, so a caller that
/// found the file by listing the directory — [`TraceStore::prune_oversized`] —
/// has a path and no name to send. Naming the file is also the narrower
/// message: the thread's job has always been to rewrite one file.
enum EvictJob {
    /// Bring this file down to the floor.
    Evict(PathBuf),
    /// Return once everything queued ahead of this has been done. The sender
    /// stays alive afterwards; a later `send` simply fails, which `append`
    /// already tolerates.
    Close,
}

/// How many bytes of one channel's trace are kept on disk, unless a config
/// names another number.
///
/// **Measured, not chosen.** Every read of a channel goes through `range`,
/// which reads the whole file and parses every line of it — `range_page`,
/// `tail_page` and `seq_bounds` are each one filter over one `range`, and
/// `seq_bounds` is literally `range(channel, 0, u64::MAX)`. So the cost of a
/// single page of a hundred records is the cost of the entire channel, and the
/// ceiling on the file is therefore also the ceiling on what a phone asking a
/// question costs the server. `tests/store.rs`'s
/// `range_page_cost_by_channel_size` is the bench; on this host, release
/// profile, records averaging about 640 bytes, the file already in page cache:
///
/// | channel | records | `range_page` | `seq_bounds` |
/// | --- | --- | --- | --- |
/// | 64 MiB | 109,124 | 179 ms | 122 ms |
/// | 128 MiB | 218,067 | 293 ms | 267 ms |
/// | 256 MiB | 435,953 | 536 ms | 448 ms |
///
/// Linear in the file, as the shape of `range` says it must be, and a floor
/// rather than a worst case: the file was warm, and a cold one adds the read.
/// The number that decided this was not the time but the memory beside it —
/// `range` collects every parsed record of the channel into one `Vec<Frame>`,
/// and the 256 MiB run peaked at 898 MB resident to answer for a page of
/// eighty frames. That is transient allocation in the daemon that also holds
/// the registry and the stop path, per request, on a machine `systemd-oomd`
/// polices by pressure across the whole user slice.
///
/// 64 MiB is the largest size at which one history page stays under a fifth of
/// a second and a quarter of a gigabyte. It is also far more trace than any
/// phone reads: `MAX_HISTORY_FRAMES` is 512 and the app's own per-channel cache
/// holds 512 records, so a full channel here is two hundred times what the
/// screen can hold.
pub const DEFAULT_TRACE_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// The half of a store the eviction thread shares with it: where the files
/// are, how big a channel may get, and one lock per channel.
///
/// The per-channel lock is what makes a rewrite safe against a live writer.
/// An eviction reads a channel's file, drops lines from the front and renames
/// a replacement over it; an append that had already opened the old file would
/// write into an inode nothing names any more and its record would be gone
/// with no error anywhere. Both sides take this lock, so only one of them is
/// ever holding that file.
///
/// Deliberately **not** the store's `next_seq` mutex. That one is a single
/// lock for every channel, so a rewrite taken under it would stall every other
/// resident's trace — and the `control` channel, which carries `stop_ack`.
/// A remote stop is the one thing that has to work when a harness is wedged,
/// so it must never queue behind somebody else's file being copied.
struct Channels {
    root: PathBuf,
    /// The most bytes one channel's file may hold before an eviction is asked
    /// for. `u64::MAX` means uncapped, and then no eviction thread exists.
    cap_bytes: u64,
    /// Keyed by the channel's **file**, not its name: an eviction queued by a
    /// directory listing knows only the path, and `file_for` is injective, so
    /// the two keys are the same key by another spelling.
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

/// Channel names reach the store from the wire, so they are mapped to a
/// filename rather than interpreted as a path. The mapping must be injective:
/// percent-encode every byte outside `[A-Za-z0-9_-]` instead of collapsing it
/// to `_`, so distinct channels (e.g. `trace/m1` and `trace_m1`) can never land
/// on the same file.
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

    /// The lock for one channel, created on first use. One entry per channel
    /// this store has ever touched, which is one per resident plus `control`.
    fn lock_for(&self, channel: &str) -> Arc<Mutex<()>> {
        self.lock_for_file(&self.file_for(channel))
    }

    /// The same lock, reached by the file rather than by the name.
    fn lock_for_file(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().expect("channel locks");
        locks.entry(path.to_path_buf()).or_default().clone()
    }

    /// Rewrites a channel's file with its oldest records dropped, until what
    /// remains is at most `target` bytes.
    ///
    /// `target` is **half** the cap, not the cap. Evicting to the line itself
    /// would mean every subsequent append is one byte over it again, and the
    /// whole file would be copied on every record for the rest of the
    /// resident's life. Half gives the channel a cap's worth of appends
    /// before the next rewrite, so the amortised cost of a record is a
    /// constant fraction of its own size rather than the size of the file.
    ///
    /// The newest record is never dropped, whatever the arithmetic says. A
    /// single record larger than `target` would otherwise take the file to
    /// nothing and lose the very thing the caller just wrote — a store that
    /// silently discards what it was handed is worse than one that is briefly
    /// over its ceiling, and the next append brings it back down anyway.
    ///
    /// Every kept line is written back newline-terminated, which is the same
    /// repair `seq_on_disk` makes for the same reason: a resident killed
    /// mid-write leaves a last line with no newline, and an append landing on
    /// it would fuse two records into one unparseable blob. A partial line
    /// that survives the eviction keeps being an unparseable line of its own,
    /// which `range` already skips.
    fn evict_to(&self, path: &Path, target: u64) -> anyhow::Result<()> {
        let lock = self.lock_for_file(path);
        let _held = lock.lock().expect("channel lock");
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            // Evicting from a channel that has since been forgotten is the
            // outcome asked for, not a failure.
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
        // the file by path on every call, so a reader either sees the whole
        // old file or the whole new one and never a half-written page.
        crate::lockfile::write_replacing(path, &out)?;
        Ok(())
    }
}

impl TraceStore {
    /// Opens the store, so that every channel *written from here on* is kept
    /// to `cap_bytes`.
    ///
    /// **Opening prunes nothing**, and that is not an oversight. This is the
    /// constructor every one-shot `tunel-cp start/handoff/resume/stop/tail`
    /// reaches through as well as the daemon, and a rewrite from a one-shot
    /// process would race the daemon's own appends: the per-channel lock that
    /// makes a rewrite safe is an in-process `Mutex`, so an append that had
    /// already opened the old inode would be lost with no error anywhere. A
    /// channel that is already over the ceiling when the store opens is
    /// brought down by [`TraceStore::prune_oversized`], which the daemon calls
    /// and a one-shot does not.
    ///
    /// The cap is per channel and applies to `control` as much as to any
    /// resident's trace: the control channel carries activity maps, cards and
    /// listings, so exempting it would leave one unbounded file behind a
    /// bounded one.
    ///
    /// `u64::MAX` is uncapped, and then nothing is evicted and no thread runs.
    pub fn open(root: &Path, cap_bytes: u64) -> anyhow::Result<Self> {
        // Create the directory already narrowed to owner-only, rather than
        // letting `create_dir_all` apply the process umask (typically 0755)
        // and closing the gap afterwards. Anything in between is a window
        // where other accounts on the host can read the traces.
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
            // Narrow again in case the directory already existed with
            // looser permissions from before this store was in charge of it.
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
                            // Everything queued before this has been done, so
                            // there is nothing left to drain.
                            EvictJob::Close => return,
                        };
                        if let Err(e) = channels.evict_to(&path, channels.cap_bytes / 2) {
                            // The trace is over its ceiling and stays there;
                            // nothing else is affected, and the next append
                            // asks again. Losing the resident over it would
                            // be a far worse answer than an oversized file.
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
        })
    }

    /// Finishes the eviction queue and waits for the thread that serves it.
    ///
    /// What this exists for is a restart. A deploy signals the daemon while an
    /// append has just queued a rewrite of a channel that is over its ceiling;
    /// without this the process dies between the two and the file stays over
    /// the ceiling until something writes to that channel again — which for a
    /// resident that was stopped by the same restart is never.
    ///
    /// Takes `&self` because nothing drops the store at shutdown: other
    /// threads hold `Arc<Cp>` clones, so the caller has a shared reference and
    /// no way to get an owned one. Idempotent, and safe to call while other
    /// threads still append — a `send` after this simply fails, and `append`
    /// already ignores that.
    ///
    /// **The wait is one file rewrite per queued job**, each bounded by
    /// `cap_bytes`; the queue holds at most one entry per channel that has
    /// overshot since the thread last looked. Neither unit sets
    /// `TimeoutStopSec`, so systemd's default of 90 seconds is what stands
    /// over this.
    pub fn close(&self) {
        let handle = self.evictor.lock().expect("the eviction thread").take();
        let Some(handle) = handle else { return };
        if let Some(tx) = &self.evict {
            // A send that fails means the thread has already returned, which
            // leaves the join below with nothing to wait for.
            let _ = tx.send(EvictJob::Close);
        }
        let _ = handle.join();
    }

    /// Queues every channel file that is already over the ceiling, for a store
    /// that has just been opened.
    ///
    /// **Called by the daemon and by nothing else.** `TraceStore::open` is
    /// reached by every one-shot `tunel-cp` command too, and a rewrite from
    /// one of those would race the running daemon's appends across processes,
    /// where the per-channel lock cannot reach — see [`TraceStore::open`].
    ///
    /// Lowering `trace_cap_bytes` and restarting is the case this serves:
    /// without it a channel only ever comes down when it is next appended to,
    /// so a stopped resident's oversized trace stays oversized for good.
    ///
    /// The files are found by listing the directory, because the encoding
    /// `file_for` applies to a channel name has no inverse. The names it can
    /// produce are the filter: `.jsonl`, and a stem of nothing but the
    /// characters that encoding emits. Anything else in the directory — the
    /// nonce log, a launcher's prompt file, a half-written temporary — belongs
    /// to somebody else and is left alone.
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

    /// How many whole-channel reads this store has served since it was opened
    /// — every [`TraceStore::range`] call, and so every `range_page`,
    /// `seq_bounds` and `tail_page` call too, since each of those is a `range`
    /// with a filter over it. See the `range_reads` field for what a test does
    /// with it.
    #[cfg(feature = "testing")]
    pub fn range_reads(&self) -> u64 {
        self.range_reads.load(std::sync::atomic::Ordering::Relaxed)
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

        // Residents in this system are routinely stopped with SIGKILL, so a
        // write can be interrupted after some bytes land but before the
        // trailing newline does. That leaves a non-empty file whose last
        // line is a partial JSON fragment: an expected, recoverable state,
        // not corruption. Repair it the first time this channel's sequence
        // is derived from disk, before any further append can land on the
        // same line and fuse into one unparseable blob that both this scan
        // and `range()` would silently skip.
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

    /// Appends a frame, and asks for an eviction if that took the channel past
    /// its ceiling.
    ///
    /// **Lock order: the channel's lock, then `next_seq`, never the other way
    /// round.** The channel lock is taken first so that a write waiting behind
    /// an eviction of *its own* channel is not holding the one mutex every
    /// other channel's append needs — which would make a rewrite of one
    /// resident's trace a stall on all of them, `control` included.
    pub fn append(&self, mut frame: Frame) -> anyhow::Result<Frame> {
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

        // Only commit the sequence advance once the frame is durably on
        // disk. If the write above fails, `next` is left untouched so the
        // same sequence number is handed out again on the next attempt,
        // rather than being burned and leaving a gap that downstream
        // consumers (the PWA's "events while disconnected" marker) would
        // mistake for a lost frame.
        next.insert(frame.channel.clone(), seq + 1);
        drop(next);

        // Measured after the write and handed to the eviction thread, never
        // done here: a caller appending a record is on the delivery path and
        // must not pay for a whole file being copied. An eviction the thread
        // has not reached yet leaves the channel briefly over its ceiling,
        // which is what the ceiling being a floor-and-a-half rather than a
        // hard wall means.
        if let Some(tx) = &self.evict {
            if self.disk_bytes(&frame.channel) > self.channels.cap_bytes {
                // A send that fails means the thread is gone, which only
                // happens once the store has been closed and the process is
                // ending. Nothing to do about it, and nothing that reads the
                // trace is worse off for it.
                let _ = tx.send(EvictJob::Evict(self.file_for(&frame.channel)));
            }
        }
        Ok(frame)
    }

    /// `[from_seq, to_seq)` — matching the tunnel's `RangeRequest` semantics.
    pub fn range(&self, channel: &str, from_seq: u64, to_seq: u64) -> anyhow::Result<Vec<Frame>> {
        // Counted on entry rather than on success: a caller that read the
        // whole file and then failed to parse it still spent the time, and it
        // is the time this count exists to catch. Counted here rather than in
        // `range_page`, `seq_bounds` and `tail_page`, so a fourth way in
        // cannot be added without being counted.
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
            // Defence in depth: even if a future bug in `file_for` let two
            // channels share a file, frames from the wrong channel must
            // never be served in a range meant for this one.
            .filter(|f| f.channel == channel && f.seq >= from_seq && f.seq < to_seq)
            .collect())
    }

    /// One page of `[from_seq, to_seq)`: the pieces from the start of that
    /// window that fit within both `max_frames` and `max_bytes` of serialized
    /// JSON, resuming inside the record at `from_seq` at piece `from_part`.
    ///
    /// A count cap alone is not a bound on anything the link cares about. A
    /// trace record is whatever the harness wrote, and the encrypted transport
    /// to the phone refuses a message over 64KiB — the session fails on one and
    /// takes the WebSocket with it, so a reply that is merely "not too many
    /// frames" can still be a reply that disconnects the phone every time it
    /// asks for one. A caller walks a long range by asking again from one past
    /// the last seq it got — or, when the record at that seq was itself cut
    /// into pieces and the page ended partway through it, from the same seq at
    /// one past the last part it got. Without that second resume point a page
    /// boundary landing inside a chunked record would either skip the rest of
    /// it forever or re-request the piece already delivered, spinning.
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
    /// `None` and `Some((0, 0))` are different answers and a caller must keep
    /// them apart: a gap announced to the phone for records that were never
    /// written is a marker nothing can ever satisfy, because no range request
    /// will return them.
    ///
    /// The low bound is read rather than assumed to be 1. Sequences are
    /// per-channel and continue across a restart, but a channel's file is not
    /// guaranteed to still begin at its first record.
    pub fn seq_bounds(&self, channel: &str) -> anyhow::Result<Option<(u64, u64)>> {
        let frames = self.range(channel, 0, u64::MAX)?;
        let lo = frames.iter().map(|f| f.seq).min();
        let hi = frames.iter().map(|f| f.seq).max();
        Ok(lo.zip(hi))
    }

    /// The newest `tail` records with `seq > after_seq`, oldest-first, bounded
    /// by the same `max_frames`/`max_bytes` page limits `range_page` uses.
    ///
    /// The tail is taken over *distinct sequences*, not over frames. A record
    /// above the frame ceiling leaves this function as several pieces sharing
    /// its sequence, so counting frames would cut the boundary record in half:
    /// the phone would hold pieces it can never rejoin and would render the
    /// record as a blank, with nothing in the trace saying anything is
    /// missing. Selecting sequences first and expanding to pieces afterwards
    /// means a record is either wholly in the tail or wholly outside it.
    ///
    /// The page bounds still apply on top, exactly as for `range_page`: a page
    /// can end inside a record and the caller resumes at `(seq, part)`.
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

    /// The on-disk path for a channel's file. Exposed for a reader that wants
    /// to follow a channel incrementally — seeking to a remembered offset and
    /// reading only what was appended since — rather than through `range`,
    /// whose cost is the whole file on every call. See `Cp::tail`.
    pub fn channel_path(&self, channel: &str) -> PathBuf {
        self.file_for(channel)
    }

    pub fn disk_bytes(&self, channel: &str) -> u64 {
        std::fs::metadata(self.file_for(channel))
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Deletes a channel's file. Absent is the outcome asked for, so it is not
    /// an error — the caller's question is whether the trace is gone, not
    /// whether this call is what removed it.
    ///
    /// Goes through `file_for` like every other path in this module: the
    /// channel-to-filename encoding lives in exactly one place, and a second
    /// spelling of it is how a delete misses the file it meant.
    pub fn remove_channel(&self, channel: &str) -> anyhow::Result<()> {
        // Under the channel's own lock, so a rewrite that is already holding
        // this file cannot rename its copy back over the removal and resurrect
        // a trace the operator asked to be forgotten.
        let lock = self.channels.lock_for(channel);
        let _held = lock.lock().expect("channel lock");
        match std::fs::remove_file(self.file_for(channel)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow::Error::from(e)),
        }
    }
}

/// Live payload ceiling below the tunnel's per-frame limit, leaving room for
/// a frame's own overhead (sequence, part/parts, envelope). This is a
/// property of a single frame, not of a page or of a live connection, so it
/// lives beside the splitting logic rather than beside either caller: both
/// `Cp::publish` (the live path) and `page` below (the history path) cut a
/// record's pieces to this same ceiling, which is what makes the pieces
/// themselves — count, `part` numbering, bytes — identical whichever path
/// produced them. `page`'s own `max_bytes` is a different quantity (how much
/// of a history *reply* the pieces are allowed to fill) and must never be
/// used for this; the two were briefly conflated by reusing one parameter for
/// both, which cut a chunked record differently depending on which path
/// delivered it.
pub const MAX_DELIVER_BYTES: usize = MAX_FRAME_BYTES - 1024;

/// The leading page of `frames`, walking pieces rather than whole records so a
/// page boundary can fall inside a chunked one. Pure, so the property the
/// phone depends on — pages that tile the range with no gap and no repeat —
/// is testable without a store.
///
/// `from_part` resumes inside the first record of `frames` only: it names
/// `from_seq`'s own resume point, and every record after it is entered from
/// its own beginning. That pairing is checked, not assumed: `from_part` is
/// only ever applied to a frame whose `seq` is `from_seq`. `frames` is a
/// `range` result, so its first element is only ever *skipped past*
/// `from_seq` (never before it) — but skipped past is exactly what happens
/// when the record at `from_seq` is absent (a gap in what is on disk, or a
/// caller naming a `from_seq` that was never written). Applying a stale
/// `from_part` to whatever record happens to lead the range in that case
/// would silently drop that record's own leading pieces.
///
/// `max_bytes` bounds only the *page* — how much of a history reply the
/// pieces collected here are allowed to fill, capped well below the Noise
/// message ceiling. It has nothing to do with where a record is cut into
/// pieces: that ceiling is `MAX_DELIVER_BYTES`, fixed and shared with the
/// live path, so a page and a page's own budget can disagree about how many
/// pieces fit together without ever disagreeing about what the pieces are.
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
        // The size the link will actually carry, measured rather than
        // estimated: a body is arbitrary JSON and its escaped length is not a
        // function of anything cheaper to look at.
        let size = serde_json::to_string(&frame)
            .map(|s| s.len())
            .unwrap_or(usize::MAX);
        let pieces = if size > MAX_CHUNKED_BYTES {
            vec![oversize_marker(&frame, size)]
        } else {
            split_record(&frame, MAX_DELIVER_BYTES)
        };
        // Only the first record of a page is entered part-way: `from_part`
        // belongs to `from_seq`, and everything after it starts at nothing.
        for p in pieces.into_iter().skip(std::mem::take(&mut skip) as usize) {
            if out.len() >= max_frames {
                return out;
            }
            let size = serde_json::to_string(&p)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if bytes + size > max_bytes {
                if out.is_empty() {
                    // A single piece already at MAX_DELIVER_BYTES routinely
                    // exceeds a history page's own (smaller) budget — that is
                    // expected, not a rare failure, precisely because the two
                    // ceilings are independent. It is still not sent as a
                    // page of zero: a page this walk cannot fill any fuller
                    // is still one piece further than the caller had, and
                    // sending nothing would stall the walk here forever.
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

/// Stands in for a record too large to send, at its own sequence number.
///
/// Used on both paths a frame can take to the phone — the live delivery in
/// `Cp::publish` and a page of replayed history — so the same thing appears in
/// the trace whichever way the phone arrives at that sequence.
///
/// Built field by field from the frame's *identity* — where it sits, not what
/// it says — plus a body of fixed shape. Nothing of the record's content is
/// carried over, so the marker's size is a function of the channel name and a
/// byte count, never of the record it replaces: a two-megabyte record and a
/// sixty-kilobyte one both produce a few hundred bytes here. The identity
/// fields are this daemon's own construction (`trace/<model id>` and a fixed
/// kind), which is what keeps that few hundred bounded.
///
/// `blob_ref` is deliberately left empty: nothing reads it, and a pointer to a
/// fetch that does not exist would be worse than the plain statement that the
/// record is on the server.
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

/// The largest record delivered in pieces. Past it the marker still stands:
/// nineteen frames is already a lot to reassemble on a phone, and a record
/// beyond this is not something anyone reads on one.
pub const MAX_CHUNKED_BYTES: usize = 1024 * 1024;

/// A record too large for one frame, as the pieces that will carry it.
///
/// Every piece keeps the record's own sequence — the store holds one record
/// there and that must stay true — and is told apart by `part`. The payload is
/// the record's serialized body, cut at **character** boundaries: a body is
/// arbitrary JSON, and half of a multi-byte character is not text, so a byte
/// slice would produce pieces that cannot be parsed even once rejoined.
///
/// A cut is chosen by measuring the piece it would produce, not by estimating
/// from a byte count: the chunk is carried as a JSON string, so a `"` or `\`
/// landing inside it costs two bytes once escaped, and a raw-byte budget
/// silently overruns `max_bytes` on exactly the slices that contain one — in
/// practice the first and last, where the body's own `{"..."}` structure sits.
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

/// The longest prefix of `rest`, cut at a character boundary, whose piece
/// serializes to at most `max_bytes`.
///
/// Measured against the widest digit width a `u32` `part`/`parts` field can
/// ever need (ten digits), not the real ones: the real part and total-parts
/// numbers are not known until every slice in the record has been cut, and
/// checking against a value at least as wide as they can ever be means the
/// digit width finally used can never make a finished piece bigger than what
/// was verified here.
///
/// A piece only grows as its slice grows, so whether it fits is `true` up to
/// some prefix length and `false` after — a plain find-the-boundary binary
/// search over the valid cut points, rather than a shrink-until-it-fits loop
/// with no obvious bound on how many times it runs.
fn largest_fitting_prefix(frame: &Frame, rest: &str, max_bytes: usize) -> usize {
    let fits = |cut: usize| -> bool {
        serde_json::to_string(&piece(frame, &rest[..cut], u32::MAX, u32::MAX))
            .map(|s| s.len() <= max_bytes)
            .unwrap_or(false)
    };

    // Every valid non-empty cut point, in order.
    let boundaries: Vec<usize> = rest
        .char_indices()
        .skip(1)
        .map(|(i, _)| i)
        .chain(std::iter::once(rest.len()))
        .collect();

    let first = boundaries[0];
    if !fits(first) {
        // A single character wider than the budget would otherwise have no
        // valid cut at all. The budget is kilobytes and even a fully escaped
        // character is a handful of bytes, so this is unreachable in
        // practice; take it whole rather than loop forever.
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
/// one. Written here beside `split_record` so the pair can be tested as
/// inverses; the app carries its own copy of the same rule.
pub fn joined_body(pieces: &[Frame]) -> Option<serde_json::Value> {
    let mut text = String::new();
    for p in pieces {
        text.push_str(p.body.as_ref()?.get("chunk")?.as_str()?);
    }
    serde_json::from_str(&text).ok()
}

//! Freshness and single use for device-signed commands.
//!
//! A signature authenticates the signer and payload bytes, but not when the
//! command was signed or whether it has already been admitted. Without further
//! checks, a captured payload could execute again while the key remains enrolled.
//!
//! The check in [`check_issued_at`] bounds the age and future timestamp of a
//! command. The log in [`NonceLog`] records device/nonce pairs to prevent replay
//! within that window, including across daemon restarts.
//!
//! Both daemons check against independent logs: `tunneld` checks every signed
//! kind, and the control plane checks those forwarded to it. The control-plane
//! link has no authentication of its own, so neither daemon may rely solely on
//! the other's checks. This is also why both daemons parse signed payloads
//! strictly (see [`crate::action`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::action::SignedAction;
use crate::command::NonceRule;
use crate::link::RefusalReason;

/// Map each `(device, nonce)` pair to its retention timestamp. Share the type
/// between reads, pruning, and storage so those representations stay consistent.
type Spent = HashMap<(String, String), u64>;

/// The interval allows clock skew and delayed delivery within it on either side
/// of server time. Network-synchronized phone and server clocks should fit, and
/// a command queued during a short outage can still arrive fresh. The app waits
/// for acknowledgements without resending, so this bounds delivery delay, not
/// client retries.
pub const FRESHNESS_WINDOW_MS: u64 = 5 * 60 * 1000;

/// Missing timestamps deserialize to zero and are refused as [`Stale`].
///
/// The installed app stamps every signed command. An older app that omits the
/// field must update. Freshness cannot be established without a timestamp,
/// even if the signature is valid.
///
/// Introducing a signed field requires coordinated deployment: an app sending
/// it before the server accepts it fails `deny_unknown_fields`, while refusing
/// omission before the app stamps it rejects all signed commands from that app.
/// An app can remain on older code after a server deploy, so the transition
/// cannot assume simultaneous updates.
/// Temporary zero acceptance allowed that transition. It is no longer needed.
///
/// The existing `stale` refusal sentence also applies to missing timestamps.
/// Only server diagnostics need to distinguish an absent stamp from an expired
/// one. Both daemons log that distinction and the device.
pub const UNSTAMPED: u64 = 0;

/// The cap bounds retained notes even within the freshness window. An enrolled
/// device can generate signed commands faster than an operator can tap them.
/// Evict the oldest under that load rather than grow memory without bound: the device
/// generating those commands can already sign a new command to repeat an action.
pub const NONCE_LOG_CAP: usize = 4096;

/// The command was signed too long ago, or claims to have been signed too far
/// in the future, to still be acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the command was signed outside the freshness window")]
pub struct Stale;

/// This device/nonce pair was already admitted, regardless of the command kind
/// or the handler's eventual outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a command with this nonce has already been carried out")]
pub struct Replayed;

/// The result records whether [`NonceLog::note`] persisted its replay record.
///
/// The crate has no logging dependency, so the caller logs persistence failures
/// with the device and command. A failed write must not refuse the operator's
/// stop. The retained in-memory record still prevents replay, but is lost on
/// restart.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Persistence {
    /// Persisted for replay checks after restart.
    Durable,
    /// Retained only in memory, with the persistence failure.
    InMemoryOnly(String),
}

/// The function rejects timestamps too far in the past or future, and rejects
/// [`UNSTAMPED`].
///
/// A future timestamp needs the same bound: otherwise a payload stamped a year
/// ahead could remain usable for that year. Missing and expired timestamps use
/// the same refusal reason, as described on [`UNSTAMPED`].
pub fn check_issued_at(issued_at: u64, now_ms: u64) -> Result<(), Stale> {
    if issued_at == UNSTAMPED {
        // Handle missing timestamps explicitly so callers can distinguish them
        // from expired stamps in their logs.
        return Err(Stale);
    }
    if now_ms.abs_diff(issued_at) > FRESHNESS_WINDOW_MS {
        return Err(Stale);
    }
    Ok(())
}

/// Encode each note as JSON rather than a separator-delimited record. Nonces
/// come from signed payloads with no character restriction, so a sender could
/// otherwise insert record separators.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    /// The log uses this timestamp to retain the note for a full window after
    /// the later of signing time and arrival.
    /// A future stamp within the window stays fresh until a window after that
    /// stamp. Pruning by arrival alone would permit replay before then.
    at: u64,
    device: String,
    nonce: String,
}

/// The log retains admitted device/nonce pairs while their timestamps remain
/// acceptable, subject to [`NONCE_LOG_CAP`]. It persists them so deploy restarts
/// do not make captured commands replayable again.
///
/// Only the daemon calls [`Self::note`]: `tunneld` subcommands do not parse
/// signed payloads, and control-plane one-shot commands do not receive phone
/// frames. Other processes may open the log. Serialize their pruning rewrites
/// with daemon writes so they cannot overwrite a note added during their read.
#[derive(Debug)]
pub struct NonceLog {
    path: PathBuf,
    lock_path: PathBuf,
    window_ms: u64,
    seen: Mutex<Spent>,
}

impl NonceLog {
    /// Load retained notes, pruning entries older than `window_ms`. Rewrite the
    /// file if entries were discarded, including invalid or duplicate records.
    /// This keeps the log bounded by retention rather than command history.
    ///
    /// Opening a missing log creates no file or directory. With nothing to prune,
    /// opening also creates no lock file.
    pub fn open(path: &Path, window_ms: u64) -> anyhow::Result<Self> {
        let log = Self {
            path: path.to_path_buf(),
            lock_path: crate::lockfile::sibling(path, ".lock"),
            window_ms,
            seen: Mutex::new(HashMap::new()),
        };
        let (seen, aged) = log.read_pruned()?;
        if !aged {
            // Avoid creating a lock file for an unchanged or missing log. Tests of
            // adjacent daemon state depend on an empty directory staying empty.
            *log.seen.lock().expect("nonce log poisoned") = seen;
            return Ok(log);
        }
        // Re-read after acquiring the file lock. Another process may open the
        // log while the daemon writes. Rewriting the unlocked snapshot could
        // discard notes the daemon added between the read and acquisition.
        let _lock = log.lock()?;
        let (seen, _) = log.read_pruned()?;
        *log.seen.lock().expect("nonce log poisoned") = seen;
        log.persist_locked()?;
        Ok(log)
    }

    /// Return retained entries and whether any nonblank record was discarded.
    fn read_pruned(&self) -> anyhow::Result<(Spent, bool)> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(anyhow::anyhow!("reading {}: {err}", self.path.display()));
            }
        };
        let now = crate::frame::now_ms();
        let mut seen = Spent::new();
        let mut lines = 0usize;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            lines += 1;
            // Skip damaged records so replay-defense state cannot prevent daemon
            // startup and make the tunnel unavailable.
            let Ok(note) = serde_json::from_str::<Note>(line) else {
                continue;
            };
            if now.saturating_sub(note.at) > self.window_ms {
                continue;
            }
            seen.insert((note.device, note.nonce), note.at);
        }
        let aged = lines != seen.len();
        Ok((seen, aged))
    }

    /// The method records a device/nonce pair, rejecting one already retained.
    ///
    /// The caller must first validate `issued_at` with [`check_issued_at`]. This
    /// method uses it only for retention and does not check freshness again.
    pub fn note(
        &self,
        device_id: &str,
        nonce: &str,
        issued_at: u64,
    ) -> Result<Persistence, Replayed> {
        let now = crate::frame::now_ms();
        let at = issued_at.max(now);
        // Acquire the file lock before the map lock, as in `open`, so persistence
        // follows admission order. If locking fails, retain the note in memory
        // and report [`Persistence::InMemoryOnly`] instead of refusing the command.
        let locked = self.lock();
        {
            let mut seen = self.seen.lock().expect("nonce log poisoned");
            // Prune on admission too so a long-running daemon does not retain
            // every command since startup.
            seen.retain(|_, kept| now.saturating_sub(*kept) <= self.window_ms);
            let key = (device_id.to_string(), nonce.to_string());
            if seen.contains_key(&key) {
                return Err(Replayed);
            }
            seen.insert(key, at);
            while seen.len() > NONCE_LOG_CAP {
                let Some(oldest) = seen
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                seen.remove(&oldest);
            }
        }
        Ok(match locked {
            Err(err) => Persistence::InMemoryOnly(err.to_string()),
            Ok(guard) => {
                let written = match self.persist_locked() {
                    Ok(()) => Persistence::Durable,
                    Err(err) => Persistence::InMemoryOnly(err.to_string()),
                };
                drop(guard);
                written
            }
        })
    }

    /// Replace rather than append so pruning shrinks the file without a restart.
    /// Retention and [`NONCE_LOG_CAP`] bound each rewrite. Atomic replacement by
    /// [`crate::lockfile::write_replacing`] preserves the previous log if a crash
    /// interrupts the write, rather than leaving a truncated file.
    ///
    /// The caller must hold [`Self::lock`]. Acquiring it again here would deadlock.
    fn persist_locked(&self) -> anyhow::Result<()> {
        let text = {
            let seen = self.seen.lock().expect("nonce log poisoned");
            let mut lines = String::new();
            for ((device, nonce), at) in seen.iter() {
                let note = Note {
                    at: *at,
                    device: device.clone(),
                    nonce: nonce.clone(),
                };
                lines.push_str(&serde_json::to_string(&note)?);
                lines.push('\n');
            }
            lines
        };
        crate::lockfile::write_replacing(&self.path, &text)
            .map_err(|e| anyhow::anyhow!("writing {}: {e}", self.path.display()))
    }

    /// Serialize daemon writes with pruning rewrites by other processes that open
    /// the log. Only the daemon adds notes.
    fn lock(&self) -> anyhow::Result<crate::lockfile::FileLock> {
        crate::lockfile::exclusive(&self.lock_path, true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Admitted {
    /// The variant records whether the spent nonce was persisted for restart.
    Spent(Persistence),
    /// An optional nonce was absent or empty. The command has no single-use
    /// protection.
    NothingSpent,
}

/// Both daemons apply this admission order against their own nonce logs.
/// The caller must first verify the signature, parse, and check the action word.
///
/// First reject an empty required nonce as [`RefusalReason::Malformed`], even
/// if the action struct omitted its nonce deserializer. Next check freshness,
/// so a stale command cannot spend a nonce that the device may send again.
/// Then admit an empty optional nonce without spending, or record a nonempty
/// nonce for single use.
///
/// Use the session's `device_id`, never a payload field. Nonces are spent per
/// device across all command kinds.
///
/// Persistence failure does not refuse a stop. The retained memory record still
/// prevents replay until restart. The caller logs the [`Persistence`] in
/// [`Admitted::Spent`].
pub fn admit(
    rule: NonceRule,
    device_id: &str,
    action: &SignedAction,
    log: &NonceLog,
    now_ms: u64,
) -> Result<Admitted, RefusalReason> {
    let empty = action.nonce().is_empty();
    if empty && rule == NonceRule::Required {
        return Err(RefusalReason::Malformed);
    }
    check_issued_at(action.issued_at(), now_ms).map_err(|Stale| RefusalReason::Stale)?;
    if empty {
        return Ok(Admitted::NothingSpent);
    }
    log.note(device_id, action.nonce(), action.issued_at())
        .map(Admitted::Spent)
        .map_err(|Replayed| RefusalReason::Replayed)
}

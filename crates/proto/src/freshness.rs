//! Freshness and single use for the signed commands a device sends.
//!
//! A signature proves who wrote a command and that nothing changed it. It says
//! nothing at all about *when* it was written, so a signed payload captured
//! once is a command that can be run again for as long as the key stays
//! enrolled — a stop, a forget, a launch into a directory the operator once
//! chose. The nonce every action already carries correlates an acknowledgement
//! with the request that asked for it and was never replay defence; its own
//! doc comment says so.
//!
//! Two checks close that, and they are separate because they answer different
//! questions and fail for different reasons. [`check_issued_at`] asks whether
//! the command was signed recently enough to still mean anything, which bounds
//! how long a captured payload is worth keeping. [`NonceLog`] asks whether this
//! exact command has already been carried out, which is what makes it
//! single-use inside that window.
//!
//! **Both daemons run both checks, against their own logs.** `tunneld` sees
//! every signed kind at the trust boundary; the control plane sees the subset
//! that reaches it, over a loopback link with no authentication of its own.
//! Neither may be the only enforcer, for the same reason the strict parse is
//! run twice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::action::SignedAction;
use crate::command::NonceRule;
use crate::link::RefusalReason;

/// What a [`NonceLog`] remembers: `(device, nonce)` against the instant the
/// note is kept from. Its own name because the read, the prune and the map all
/// have to agree on it and a tuple written out three times is three chances to
/// disagree.
type Spent = HashMap<(String, String), u64>;

/// How far either side of this server's clock a signed command may claim to
/// have been signed and still be carried out.
///
/// Five minutes each way. A phone and a server that both set their clocks from
/// the network meet that comfortably, and it is wide enough that a stop typed
/// during a short outage and delivered when the link comes back is still
/// fresh — the app awaits acknowledgements and does not resend, so this window
/// is about how long delivery can take, not about how often a client retries.
pub const FRESHNESS_WINDOW_MS: u64 = 5 * 60 * 1000;

/// What `issued_at` reads as when the app that signed the payload predates the
/// field: nothing was written, so the `#[serde(default)]` leaves zero.
///
/// **Refused, as [`Stale`].** A command that says nothing about when it was
/// signed is a command whose freshness cannot be judged at all, which is
/// exactly the payload the check exists to stop being worth capturing. It was
/// carried for one release, and the reason was the deploy order rather than the
/// protocol: every action struct is `#[serde(deny_unknown_fields)]`, so an app
/// that stamps the field before the server accepts it has every command refused
/// as an unknown field, and a server that refuses zero before the app stamps
/// refuses every stop — and the service worker re-fetches only on a cold
/// launch, so the two deploys cannot be made simultaneous. That release has
/// shipped and the app stamps every command it signs, so the only device that
/// can send a zero now is one running a build older than the server's, and a
/// cold launch is what the deploy already asks the operator for.
///
/// Refused under the word `stale` and not a word of its own: what the operator
/// sees is a sentence they have already been shown, and the difference between
/// "signed too long ago" and "would not say when it was signed" is a
/// distinction only the server can act on. Both daemons name the device in
/// their log when they refuse one, which is where that distinction lives.
pub const UNSTAMPED: u64 = 0;

/// How many notes a [`NonceLog`] keeps, whatever the window says.
///
/// The window is the real bound and this is the backstop under it: an enrolled
/// device can send signed commands as fast as the link carries them, and every
/// one of them is a note that lives for the window. Sized far above any number
/// of commands a person taps out, so reaching it means something is generating
/// them — at which point forgetting the oldest is the right failure, since the
/// device doing the forgetting is one that could simply send the command again.
pub const NONCE_LOG_CAP: usize = 4096;

/// The command was signed too long ago, or claims to have been signed too far
/// in the future, to still be acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the command was signed outside the freshness window")]
pub struct Stale;

/// A command carrying this nonce has already been carried out for this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a command with this nonce has already been carried out")]
pub struct Replayed;

/// Whether the note [`NonceLog::note`] just took survives this process.
///
/// Returned rather than logged here because `proto` carries no logging
/// dependency, and swallowed rather than returned as an error because a log
/// that cannot be written must not refuse the operator's stop: an in-memory
/// note still makes the command single-use for as long as this daemon runs,
/// and it is only a restart that would forget it. The caller says so in its own
/// log, where the device and the command are already named.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Persistence {
    /// On disk: a replay is refused across a restart.
    Durable,
    /// Held only in memory, with what went wrong.
    InMemoryOnly(String),
}

/// Whether a command signed at `issued_at` is fresh enough to carry out.
///
/// Symmetric: a claim far in the future is refused as well as one far in the
/// past, because a clock this server cannot check is not evidence in either
/// direction, and a payload stamped a year ahead would otherwise be a command
/// with a year of validity left in it.
///
/// [`UNSTAMPED`] is refused; read that constant for why a command that will not
/// say when it was signed is refused under the same word as one signed too long
/// ago.
pub fn check_issued_at(issued_at: u64, now_ms: u64) -> Result<(), Stale> {
    if issued_at == UNSTAMPED {
        // Named rather than left to the arithmetic below, which would refuse it
        // too: zero is a window's distance from any clock reading a running
        // server sees. A refusal read out of a subtraction says nothing about
        // which case it is, and this is the one a device reaches by being out
        // of date rather than by replaying anything — the callers log it as
        // such.
        return Err(Stale);
    }
    if now_ms.abs_diff(issued_at) > FRESHNESS_WINDOW_MS {
        return Err(Stale);
    }
    Ok(())
}

/// One remembered command, as it is written down.
///
/// JSON per line rather than a delimited record because a nonce is the
/// device's own bytes: it is read out of the signed payload and nothing bounds
/// which characters are in it, so a format with a separator would be a format a
/// signer chooses how to parse.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    /// Until when this note has to be kept, expressed as the instant it counts
    /// from: the later of when the device says it signed the command and when
    /// this server saw it. The later of the two, because a payload stamped
    /// inside the window *ahead* of now is still fresh for a window after that
    /// stamp — pruning by arrival alone would forget it while it was still
    /// acceptable.
    at: u64,
    device: String,
    nonce: String,
}

/// The commands already carried out, remembered for as long as one of them
/// could still be replayed.
///
/// **Durable, and that is the whole point.** Both daemons restart on every
/// deploy, and a set that lived only in memory would make every signed command
/// captured before a deploy replayable after it — which is precisely the window
/// an attacker who has one has the most time to use.
///
/// **Single writer.** `tunneld`'s subcommands never read a signed payload and
/// the control plane's one-shot commands never see a phone's frame, so the
/// process holding the daemon is the only one that ever calls [`Self::note`].
/// A second process that merely *opens* the log is ordered against it by a
/// lock file all the same, so the pruning rewrite cannot drop a note the daemon
/// took while it was reading.
#[derive(Debug)]
pub struct NonceLog {
    path: PathBuf,
    lock_path: PathBuf,
    window_ms: u64,
    seen: Mutex<Spent>,
}

impl NonceLog {
    /// Reads the log at `path`, dropping everything already older than
    /// `window_ms` and rewriting the file when anything was dropped.
    ///
    /// The prune is what bounds the file: a note is worth keeping only while a
    /// command carrying it could still pass [`check_issued_at`], so the log
    /// holds a window's worth of commands rather than every command ever sent.
    ///
    /// **Writes nothing, and creates nothing, unless there is something to
    /// drop.** A log that does not exist yet is an empty one, and opening it
    /// leaves its directory exactly as it was.
    pub fn open(path: &Path, window_ms: u64) -> anyhow::Result<Self> {
        let log = Self {
            path: path.to_path_buf(),
            lock_path: crate::lockfile::sibling(path, ".lock"),
            window_ms,
            seen: Mutex::new(HashMap::new()),
        };
        let (seen, aged) = log.read_pruned()?;
        if !aged {
            // Nothing to write, so nothing is locked and nothing is created —
            // opening a log that does not exist yet leaves the directory as it
            // found it. That matters because both daemons keep this beside
            // state whose emptiness other tests assert.
            *log.seen.lock().expect("nonce log poisoned") = seen;
            return Ok(log);
        }
        // Read again under the lock rather than rewriting what the first read
        // saw: the only process that *notes* is the daemon, but any process may
        // open the same log, and publishing a view taken before the lock would
        // drop whatever the daemon wrote in between.
        let _lock = log.lock()?;
        let (seen, _) = log.read_pruned()?;
        *log.seen.lock().expect("nonce log poisoned") = seen;
        log.persist_locked()?;
        Ok(log)
    }

    /// The file as it stands, minus everything already older than the window,
    /// and whether anything was left out.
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
            // A line this build cannot read is dropped rather than fatal. The
            // log is a defence, not state anything else depends on, and a
            // daemon that refused to start on one damaged line would be a
            // tunnel taken down by the file that exists to protect it.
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

    /// Records that this device has sent this nonce, or reports that it
    /// already had.
    ///
    /// `issued_at` is the device's own claim and is used only to decide how
    /// long the note is kept; [`check_issued_at`] has already decided whether
    /// the claim is acceptable, and this is not a second place to make that
    /// judgement.
    pub fn note(
        &self,
        device_id: &str,
        nonce: &str,
        issued_at: u64,
    ) -> Result<Persistence, Replayed> {
        let now = crate::frame::now_ms();
        let at = issued_at.max(now);
        // The file lock first and the map second, here and in `open`, so the
        // order the log is written in cannot differ from the order it was
        // decided in. A lock that cannot be taken is not a refusal: see
        // [`Persistence`].
        let locked = self.lock();
        {
            let mut seen = self.seen.lock().expect("nonce log poisoned");
            // Pruned on the way in as well as at open, or a daemon that runs
            // for months holds every signed command it has ever seen.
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

    /// Writes the whole log out, replacing what was there.
    ///
    /// A replacement rather than an append, because the file has to shrink as
    /// well as grow: pruning happens on every note, and an append-only file
    /// would grow for the life of the process and only ever be cut down by a
    /// restart. What is written is small by construction — a window's worth of
    /// signed commands, capped at [`NONCE_LOG_CAP`] — and
    /// [`crate::lockfile::write_replacing`] is atomic, so a crash mid-write
    /// leaves the previous log rather than a truncated one.
    /// The caller holds [`Self::lock`]; see the note in [`Self::open`] for
    /// what taking it twice would do.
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

    /// Orders this process's rewrite against any other process that opens the
    /// same log. Only one process ever *notes*; a second one reading the file
    /// while this one replaces it is what this closes.
    fn lock(&self) -> anyhow::Result<crate::lockfile::FileLock> {
        crate::lockfile::exclusive(&self.lock_path, true)
    }
}

/// What [`admit`] did with a command it let through.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Admitted {
    /// The nonce was noted, and whether that note survives a restart.
    Spent(Persistence),
    /// An optional nonce was absent or empty, so nothing was spent and the
    /// command is not single-use.
    NothingSpent,
}

/// Whether a verified, parsed and re-kinded signed command may be carried
/// out: the one rule both daemons apply, each against its own log.
///
/// **The order is the rule.** An empty nonce where the table requires one is
/// refused as [`RefusalReason::Malformed`] before anything else, whatever the
/// action's struct says about it, so a signed kind that forgot its attribute
/// still cannot be replayed through an empty nonce. Freshness is judged next
/// and before the spend, so a stale command does not burn the nonce the device
/// will send again. Only then is an optional empty nonce let through spending
/// nothing, and every other nonce noted.
///
/// `device_id` is the session's device, never one read from the payload: a
/// nonce is spent per device, across every command kind.
///
/// A note kept only in memory is not a refusal: the command is still single
/// use for as long as the daemon runs, and refusing the operator's stop
/// because a file could not be written would be the worse failure. The caller
/// says so in its own log, from [`Admitted::Spent`]'s [`Persistence`].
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

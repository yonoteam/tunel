//! The updater's durable state: what is staged, what has been approved, and
//! what is installed.
//!
//! The running daemon and the one-shot desk commands (`tunel-updated trust
//! <fingerprint>` and the others) are separate processes that share only this
//! directory. [`Store::open`] therefore takes an exclusive lock on the whole
//! directory for the `Store`'s lifetime, as `crates/tunel-cp/src/registry.rs`'s
//! `Registry::load_or_create` does. The daemon holds one `Store` for its
//! whole run, so while it runs the desk commands send their request through
//! `admin.sock` (see `crate::admin`), and they open the store directly only
//! when the daemon is not running.
//!
//! ## Layout
//!
//! ```text
//! <root>/
//!   signers/<fingerprint>.pub     # pinned deploy-approval public keys
//!   candidates/<fingerprint>.pub  # submitted, not yet trusted at the desk
//!   staged/<request_id>.bundle    # the quarantined pending bundle (at most one)
//!   staged/<request_id>.meta      # its StagedMeta, as JSON
//!   installed/<serial>.bundle     # every bundle ever installed
//!   log.jsonl                     # append-only: one LogEntry per line
//!   serial                        # decimal text of the last-issued serial
//!   watchdog.json                 # the install the watchdog is guarding, if any
//!   rollback-failed.json          # names the deploy whose rollback failed, if any
//!   previous/                     # the live build copied aside before an install
//!   .lock                         # the whole-store advisory lock
//! ```
//!
//! `watchdog.json`, `rollback-failed.json` and `previous/` belong to
//! `crate::watchdog`, whose module doc says what each means and in which
//! order they are written. This module only reads and writes them.
//!
//! `candidates/` holds a submitted key between the `deploy_enroll` frame
//! that submits it and the desk command that promotes it. It sits beside
//! `signers/` so every signer-key file is under the same lock and the same
//! root-only permissions. See [`Store::trust_candidate`].
//!
//! ## What this store guarantees about a `request_id`, and what it does not
//!
//! **Guaranteed:** at most one stage exists at a time, checked against the
//! filesystem rather than an in-memory flag (see [`Store::record_stage`]).
//! [`Store::consume_pending`] frees that slot (removes its `.meta`) in the
//! same call that returns the bytes to install, not afterwards. Once
//! `consume_pending` has run for a stage, nothing on disk says that request
//! is pending, also after a restart.
//!
//! **Not guaranteed, and left to the caller:** [`Store::record_stage`]
//! accepts any `request_id` its caller passes. It records only which id, if
//! any, is staged now, not which ids were ever used. A caller can stage
//! different bytes under a `request_id` that was already consumed, and this
//! store accepts it. The single-use property a phone's approval depends on
//! (a captured or replayed `deploy_response` cannot be applied to other
//! bytes staged under the same id) rests on `request_id` being unpredictable
//! bits minted fresh by `stage.rs`. That is a contract on this store's
//! caller. A staging path that minted a predictable or reused id would
//! defeat it without failing any check here.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use proto::identity::normalize_sign_pub;

/// The store directory `tunel-updated` uses when `--store` names none: the
/// unit's `StateDirectory`, 0700 root.
pub const DEFAULT_STORE_DIR: &str = "/var/lib/tunel-updated";
use proto::update::DeployTarget;

/// Pinned (trusted) signer keys. `CANDIDATES_DIR` holds submitted keys the
/// desk has not yet trusted. See the module doc comment.
const SIGNERS_DIR: &str = "signers";
pub(crate) const CANDIDATES_DIR: &str = "candidates";
const STAGED_DIR: &str = "staged";
const INSTALLED_DIR: &str = "installed";
const LOG_FILE: &str = "log.jsonl";
const SERIAL_FILE: &str = "serial";
/// The watchdog's state file. Public because `scripts/update-deploy.sh`
/// checks for it by this name, and a test pins that the two agree.
pub const WATCHDOG_FILE: &str = "watchdog.json";
/// The failed-rollback flag. See `crate::watchdog`.
pub const ROLLBACK_FAILED_FILE: &str = "rollback-failed.json";
/// Where the live build is copied aside before an install. See
/// `crate::watchdog`.
pub const PREVIOUS_DIR: &str = "previous";
const LOCK_FILE: &str = ".lock";

/// The default age an orphaned `staged/*.bundle` must reach before
/// [`Store::sweep_orphaned_bundles`] removes it. It matches
/// `stage.rs::SCRATCH_STALE_AGE`, for the same reason: it is much longer than
/// any real `record_stage` call takes between moving a bundle into place and
/// writing its `.meta`, so a bundle this old cannot belong to a stage still
/// being written.
pub const ORPHANED_BUNDLE_STALE_AGE: Duration = Duration::from_secs(300);

/// A pinned deploy-approval public key, read back from `signers/`.
///
/// `public_key` is the file's contents with surrounding whitespace trimmed.
/// This module preserves key text without decoding it. The ceremony and
/// verification code choose and parse the encoding, which lets this store
/// hold a candidate key it cannot verify itself. `Store::promote_candidate`
/// is the one exception: it refuses a small-order ("weak") ed25519 point
/// when the key is pinned (see its doc comment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerKey {
    pub fingerprint: String,
    pub public_key: String,
}

/// What `meta.json` inside a staged bundle claimed, plus what the updater
/// determined while staging it.
///
/// Plain fields, not a wrapper around [`crate::bundle::BundleManifest`]. That
/// type's constructor is private because its `sha256` is the value an
/// operator's signature covers, and only `bundle.rs` may create one. A caller
/// builds a `StagedMeta` by copying values out of a `BundleManifest` through
/// its accessors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedMeta {
    pub request_id: String,
    pub sha256: String,
    pub targets: Vec<DeployTarget>,
    pub staged_at: u64,
    pub expires_at: u64,
    pub provenance: String,
    #[serde(default)]
    pub claimed_commit: Option<String>,
    #[serde(default)]
    pub claimed_summary: Option<String>,
}

/// The event a [`LogEntry`] in the append-only log records. [`Self::Refused`]
/// exists so that a probe against the deploy-approval channel leaves a
/// durable record. `crates/tunel-updated/src/verify.rs`'s module doc says
/// what a `Refused` entry carries and why every refusal writes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogEvent {
    Staged,
    Approved,
    /// Written once, before the first byte of an approved install reaches a
    /// real target. It distinguishes a crash during an install from an
    /// install that never started: [`Self::Installed`] is written only after
    /// every binary and the whole `pwa/` tree are replaced, so without this
    /// entry a crash between two binaries would leave a mixed set of binaries
    /// and no record in `log.jsonl`, which reads like an approval nobody acted
    /// on. See `crate::install`'s module doc.
    Installing,
    Installed,
    RolledBack,
    Refused,
    /// No longer written: a failed restart now leads to a rollback
    /// (`crate::watchdog`). It is kept so a log written by an earlier updater
    /// still parses and replays. It recorded an install whose file steps all
    /// succeeded (`Installed` already logged for the same serial) but whose
    /// final `tunneld` restart failed. Without it the log would read
    /// `Approved, Installing, Installed`, the same as a clean install.
    RestartFailed,
    /// A rollback was attempted and did not put the previous build back.
    /// Written by `crate::watchdog` only after `rollback-failed.json`, so a
    /// crash between the two cannot lose the failure.
    RollbackFailed,
    /// An approved root command ran, and `detail` carries its exit status. Root
    /// entries carry no bundle: `sha256` is empty and `detail` holds JSON
    /// (`crate::root`). Only what follows an operator's action on the phone is
    /// logged here. A request, an expiry and a withdrawal go to tracing.
    RootRan,
    RootDeclined,
    /// A root approval was refused, and `detail` says why.
    RootRefused,
}

/// Which half of a guarded install `watchdog.json` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogPhase {
    /// Files are being replaced or the daemons restarted. An updater that
    /// starts and finds this rolls back at once.
    Installing,
    /// Both restarts returned, and a device's commit is awaited until
    /// [`WatchdogState::deadline_ms`].
    Awaiting,
}

/// The contents of `watchdog.json`, the only record of whether an install is
/// still being guarded. See `crate::watchdog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogState {
    pub request_id: String,
    pub serial: u64,
    /// The approved bundle's hash, so every log line the watchdog appends for
    /// this install names the same bytes as the `Approved` line.
    pub sha256: String,
    /// The build id the install carries (`tunel-shell-<12 hex>`), when it could
    /// be read. A device commits only when it runs this build.
    #[serde(default)]
    pub candidate_build: Option<String>,
    pub phase: WatchdogPhase,
    /// Wall-clock milliseconds after which an `awaiting` install rolls back.
    /// Absent while `installing`. Written once, when the phase changes, so a
    /// restart neither loses nor extends it.
    #[serde(default)]
    pub deadline_ms: Option<u64>,
}

/// The contents of `rollback-failed.json`: which deploy's rollback failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackFailedFlag {
    pub request_id: String,
    pub serial: u64,
    /// The `detail` of the matching `RollbackFailed` line, so a restart that
    /// finds the flag but not the line can append the same line.
    #[serde(default)]
    pub detail: Option<String>,
}

/// One line of `log.jsonl`. `serial` and `sig` are absent for a
/// [`LogEvent::Staged`] entry, because no serial is minted and no signature
/// exists yet, and present from [`LogEvent::Approved`] onward.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: u64,
    pub event: LogEvent,
    pub request_id: String,
    pub sha256: String,
    #[serde(default)]
    pub serial: Option<u64>,
    #[serde(default)]
    pub sig: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

/// The updater's durable state, rooted at one directory.
///
/// Holds an exclusive advisory lock on that directory for as long as this
/// value lives (see the module doc comment).
///
/// **`.lock`'s `flock` serializes processes, not calls within one process.**
/// `Store::open` acquires it once and holds it for this value's lifetime, so
/// two calls on one open `Store`, as with an `Arc<Store>` shared by every
/// task of an async server, are not ordered by `flock` at all.
/// [`Self::log_gate`] is the in-process critical section for that case. A
/// real two-thread race against `verify_deploy`'s check-then-write, run
/// before the gate existed, returned `Ok` to both callers every time. In some
/// runs two concurrent appends also interleaved into one unparseable line
/// (when `append_log` used two writes), which removed the single-use marker
/// `log_entries` reads on the next call. See [`Self::with_log_gate`] and
/// `verify.rs`'s module doc.
pub struct Store {
    root: PathBuf,
    _lock: FileLock,
    log_gate: Mutex<()>,
}

impl Store {
    /// Opens the store at `root`, creating its directory layout on first use,
    /// and blocks until any other holder (in this process or another) releases
    /// the lock.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        Self::prepare_layout(root)?;
        let lock = FileLock::acquire(&root.join(LOCK_FILE))?;
        Ok(Self::from_parts(root, lock))
    }

    /// Like [`Self::open`], but never waits for the lock. `Ok(None)` means
    /// another process holds it now. Every other failure is still `Err`.
    ///
    /// Two callers must not wait. A one-shot desk command (`tunel-updated
    /// trust`, `untrust` or `list`) opens the store directly only when nothing
    /// answered on `crate::admin`'s `admin.sock`, and the reason may be a daemon
    /// that is starting, already holds this lock, and has not bound the socket
    /// yet. Waiting would hang the command. And the daemon's own `run` must not
    /// block when another copy is already running, because a blocked start
    /// prints nothing and looks like a hang. Both callers instead report that
    /// another process holds the lock.
    pub fn try_open(root: &Path) -> anyhow::Result<Option<Self>> {
        Self::prepare_layout(root)?;
        match FileLock::try_acquire(&root.join(LOCK_FILE))? {
            Some(lock) => Ok(Some(Self::from_parts(root, lock))),
            None => Ok(None),
        }
    }

    /// Creates the directory layout for [`Self::open`] and [`Self::try_open`],
    /// so both create it the same way.
    fn prepare_layout(root: &Path) -> anyhow::Result<()> {
        fs::create_dir_all(root)?;
        set_dir_private(root)?;
        for dir in [SIGNERS_DIR, CANDIDATES_DIR, STAGED_DIR, INSTALLED_DIR] {
            let p = root.join(dir);
            fs::create_dir_all(&p)?;
            set_dir_private(&p)?;
        }
        Ok(())
    }

    fn from_parts(root: &Path, lock: FileLock) -> Self {
        Self {
            root: root.to_path_buf(),
            _lock: lock,
            log_gate: Mutex::new(()),
        }
    }

    /// This store's root directory. A caller only joins paths onto it (for
    /// example `crate::admin::audit_text` listing `candidates/`). Callers use
    /// this rather than a root path passed around separately from the `Store`,
    /// which could differ from the store's own, and two code paths could then
    /// filter `candidates/` by different rules.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Runs `f` with this `Store`'s in-process log gate held, so it is
    /// serialized with every other call through this gate on the same open
    /// `Store` (see the struct's doc comment for the race). `f` should do only
    /// what needs the gate: slow, unrelated I/O (reading a large staged bundle,
    /// for example) inside it would delay every other gated caller.
    ///
    /// Poisoning is recovered (`unwrap_or_else(|e| e.into_inner())`), as in
    /// `stage.rs`'s gate. The data behind this gate is durable on-disk state
    /// that a panic in `f` cannot leave inconsistent, while a poisoned gate
    /// would make every later verification in this process fail.
    pub fn with_log_gate<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    /// The trusted signer keys, best-effort. A directory that cannot be listed
    /// gives an empty list, and an entry that cannot be read is skipped.
    /// `pinned_signers` is read on every verification, so one damaged file must
    /// not remove every other signer. The desk ceremony that repairs a damaged
    /// key file runs far less often than verification.
    ///
    /// **A caller must never read an empty result as "nothing is provisioned
    /// yet, so trust the first key that answers."** An empty result is the same
    /// whether the directory could not be listed or no signer has been pinned,
    /// on purpose: a verifier that treated an I/O error as "nothing pinned yet"
    /// would reopen the first-key trust hole the desk ceremony exists to close.
    /// `verify.rs` and `ceremony.rs` must treat an empty list as "nothing can
    /// verify now", never as "any key may enroll".
    pub fn pinned_signers(&self) -> Vec<SignerKey> {
        read_pub_dir(&self.root.join(SIGNERS_DIR))
    }

    /// Records a submitted deploy-signing key as a *candidate*, not yet
    /// trusted, and returns the fingerprint it was filed under.
    ///
    /// The fingerprint is **computed from the key**: the first four bytes of
    /// its SHA-256 digest, hex-encoded to the eight characters the operator
    /// compares by eye at the desk. It is never a separate argument. When the
    /// fingerprint was a caller-supplied string,
    /// `trust_candidate("f00d", key_a)` followed by
    /// `trust_candidate("f00d", key_b)` overwrote the first submission, and a
    /// later `promote_candidate("f00d")` pinned whichever key arrived last, not
    /// the one whose fingerprint the operator compared. With a computed
    /// fingerprint, two different keys get two different paths unless SHA-256
    /// collides.
    ///
    /// Resubmitting the identical key returns the same fingerprint and changes
    /// nothing. A different key whose fingerprint matches an existing
    /// candidate's is refused rather than overwriting it. No test covers that
    /// case, because no fixture can produce two keys with the same SHA-256
    /// prefix on demand.
    pub fn trust_candidate(&self, public_key: &str) -> anyhow::Result<String> {
        let key = public_key.trim();
        if key.is_empty() {
            anyhow::bail!("a candidate key must not be empty");
        }
        let fingerprint = fingerprint_of(key);
        let path = self.root.join(CANDIDATES_DIR).join(pub_name(&fingerprint));
        if let Ok(existing) = fs::read_to_string(&path) {
            if existing.trim() == key {
                return Ok(fingerprint);
            }
            anyhow::bail!(
                "fingerprint {fingerprint} already names a different candidate key; refusing to overwrite it"
            );
        }
        write_atomic(&path, key)?;
        Ok(fingerprint)
    }

    /// Moves a candidate key into the pinned set. `tunel-updated trust
    /// <fingerprint>` runs this after the operator has compared the
    /// fingerprint by eye. A candidate is not trusted before this runs.
    ///
    /// **Refuses a small-order ("weak") ed25519 point.** This is the one place
    /// this module parses key material (`trust_candidate` files a candidate
    /// without decoding it as a curve point). It was reproduced as an exploit:
    /// pinning the identity point (`01` followed by 31 zero bytes) through
    /// `trust_candidate` and `promote_candidate`, then presenting a fixed 64-byte
    /// `deploy_sig` (`01` followed by 63 zero bytes, base64-encoded), produced a
    /// signature that verified for any message under the non-strict check
    /// `verify.rs` then used, with no secret involved. `verify.rs` now uses
    /// `verify_strict`, which refuses it when a signature is checked. This check
    /// refuses the key when it is pinned, so a weak key cannot be pinned
    /// whatever the verifying code does later. The fingerprint the operator
    /// compares is a SHA-256 of the key and looks ordinary for a weak key, so
    /// the desk comparison cannot catch this, and the refusal has to be in
    /// code.
    pub fn promote_candidate(&self, fingerprint: &str) -> anyhow::Result<()> {
        require_safe_component(fingerprint)?;
        let from = self.root.join(CANDIDATES_DIR).join(pub_name(fingerprint));
        let to = self.root.join(SIGNERS_DIR).join(pub_name(fingerprint));
        if !from.is_file() {
            anyhow::bail!("no candidate key for fingerprint {fingerprint}");
        }
        let key_text = fs::read_to_string(&from)?;
        reject_weak_signer_key(key_text.trim())?;
        place_file(&from, &to)
    }

    /// Removes a pinned signer key, so nothing it signs is trusted afterwards.
    /// `tunel-updated untrust <fingerprint>` runs this. The fingerprint must name
    /// a pinned key in full, as in [`Self::promote_candidate`]: a prefix names
    /// no file and is refused.
    pub fn untrust_signer(&self, fingerprint: &str) -> anyhow::Result<()> {
        require_safe_component(fingerprint)?;
        let path = self.root.join(SIGNERS_DIR).join(pub_name(fingerprint));
        if !path.is_file() {
            anyhow::bail!("no pinned signer key for fingerprint {fingerprint}");
        }
        fs::remove_file(&path)?;
        fsync_parent_dir(&path)?;
        Ok(())
    }

    /// Moves `bytes_path` into quarantine as the pending stage and writes its
    /// metadata beside it, refusing if a stage is already pending.
    ///
    /// The at-most-one check reads the filesystem (whether any `staged/*.meta`
    /// file exists), not [`Self::pending`]'s parsed result, so a `.meta` file
    /// this store cannot parse still occupies the slot and no second stage is
    /// written beside it.
    ///
    /// This does **not** check whether `meta.request_id` was ever staged before.
    /// See the module doc comment: `stage.rs` must mint unpredictable ids, and
    /// this method cannot enforce that from the string.
    pub fn record_stage(&self, meta: StagedMeta, bytes_path: &Path) -> anyhow::Result<()> {
        require_safe_component(&meta.request_id)?;
        if self.watchdog_state_exists() {
            // While an install is guarded, `previous/` holds the only copy of the
            // build a rollback would restore. A second install would overwrite it,
            // so nothing new may be staged until the guarded install is confirmed
            // or rolled back.
            anyhow::bail!(
                "the previous deploy is still waiting to be confirmed or rolled back; \
                 stage again once it has settled"
            );
        }
        if self.any_pending_meta_exists()? {
            anyhow::bail!("a stage is already pending; clear it before staging another");
        }
        let staged = self.root.join(STAGED_DIR);
        let bundle_dest = staged.join(bundle_name(&meta.request_id));
        let meta_dest = staged.join(meta_name(&meta.request_id));
        place_file(bytes_path, &bundle_dest)?;
        let json = serde_json::to_string_pretty(&meta)?;
        if let Err(e) = write_atomic(&meta_dest, &json) {
            // The bundle has already moved. Without a meta file it would look like a
            // pending stage nothing can read, so it is removed (best-effort) and a
            // failed stage leaves nothing for the at-most-one check to find.
            let _ = fs::remove_file(&bundle_dest);
            return Err(e);
        }
        Ok(())
    }

    /// The pending stage, if this store finds and parses exactly one. `None`
    /// when nothing is staged, when a `.meta` file cannot be parsed, and when
    /// more than one `.meta` file exists: with two, this store cannot tell which
    /// one a caller means, and taking the first `read_dir` returns would make
    /// the answer depend on directory iteration order.
    /// [`Self::record_stage`]'s occupancy check treats all of these states as
    /// occupied, so a state this method reports as `None` still blocks a new
    /// stage.
    pub fn pending(&self) -> Option<StagedMeta> {
        let paths = self.staged_meta_paths().ok()?;
        let [only] = paths.as_slice() else {
            return None;
        };
        let text = fs::read_to_string(only).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Removes everything in `staged/`, bundle and meta alike. Clearing an
    /// empty stage is not an error, so a caller racing an expiry sweep against a
    /// `cancel` does not have to tell the two apart.
    ///
    /// Each entry is checked with [`fs::symlink_metadata`], never
    /// [`Path::is_file`]: `is_file` follows a symlink and returns `false` for a
    /// dangling one, so a dangling link would be left in place while the call
    /// returned `Ok(())`. `crates/tunel-cp/src/browse.rs` warns about the same
    /// mistake: an entry that cannot be read is not an absent entry. A directory
    /// where only files and symlinks belong is refused, so this method never
    /// returns `Ok` while something it did not remove could still occupy the
    /// slot.
    pub fn clear_pending(&self) -> anyhow::Result<()> {
        let staged = self.root.join(STAGED_DIR);
        let entries = match fs::read_dir(&staged) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                anyhow::bail!(
                    "refusing to clear {}: found a directory where only files and symlinks belong",
                    path.display()
                );
            }
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// Removes every `staged/*.bundle` that has no matching `.meta` and has not
    /// been modified for at least `stale_after`. `place_file`'s
    /// cross-filesystem copy removes its partial destination on every returned
    /// error, but a process kill or power loss during the copy runs no cleanup,
    /// and this sweep removes what that leaves. It relates to `place_file` as
    /// [`crate::stage::sweep_stale_scratch_files`] relates to a scratch file an
    /// interrupted connection left.
    ///
    /// `stale_after` is a parameter so a test can pass `Duration::ZERO` and
    /// sweep at once without sleeping or forging an mtime. A real caller passes
    /// [`ORPHANED_BUNDLE_STALE_AGE`]. The age check is there for the same reason
    /// as in `stage.rs`'s scratch sweep: a sweep running while `record_stage`
    /// is between moving a bundle into place and writing its `.meta` would
    /// otherwise remove a bundle that is still being staged. That race needs a
    /// second `Store` open on the same directory, which the lock normally
    /// prevents.
    ///
    /// Best-effort and logged rather than fatal, like
    /// `stage.rs::sweep_stale_scratch_files`: a directory that cannot be listed,
    /// or an entry that cannot be inspected or removed, is skipped, because the
    /// caller at startup must still start. Returns how many files were removed.
    ///
    /// Called during updater startup, before the service sockets are bound, as
    /// [`crate::stage::serve_stage_with_config_and_gate`] runs its scratch sweep
    /// once at startup.
    pub fn sweep_orphaned_bundles(&self, stale_after: Duration) -> usize {
        let staged = self.root.join(STAGED_DIR);
        let Ok(entries) = fs::read_dir(&staged) else {
            return 0;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("bundle") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if staged.join(meta_name(stem)).is_file() {
                continue; // a live `.meta` still names this bundle
            }
            // `symlink_metadata`, not `metadata`, for the same reason as in
            // `clear_pending`: a dangling symlink is judged by its own metadata
            // and removed, not skipped because following it fails.
            let is_stale = fs::symlink_metadata(&path)
                .and_then(|m| m.modified())
                .and_then(|modified| {
                    modified
                        .elapsed()
                        .map_err(|e| io::Error::other(e.to_string()))
                })
                .is_ok_and(|age| age >= stale_after);
            if !is_stale {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    removed += 1;
                    tracing::info!(
                        path = %path.display(),
                        "store: removed an orphaned staged bundle with no matching .meta"
                    );
                }
                Err(err) => tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "store: could not remove an orphaned staged bundle"
                ),
            }
        }
        removed
    }

    fn any_pending_meta_exists(&self) -> anyhow::Result<bool> {
        Ok(!self.staged_meta_paths()?.is_empty())
    }

    /// Every `.meta` file directly inside `staged/`, in `read_dir` order. Each
    /// caller decides what zero, one, or several mean for it. A missing
    /// `staged/` directory gives an empty list, not an error, because nothing
    /// having been staged is an ordinary state.
    fn staged_meta_paths(&self) -> anyhow::Result<Vec<PathBuf>> {
        let staged = self.root.join(STAGED_DIR);
        let entries = match fs::read_dir(&staged) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("meta") {
                out.push(path);
            }
        }
        Ok(out)
    }

    /// Consumes the pending stage: moves its quarantined bundle to
    /// `installed/<serial>.bundle`, then removes its `.meta`, and returns the
    /// parsed [`StagedMeta`] and the bundle's new location to install from.
    ///
    /// **This is the only public way to move a bundle from `staged/` to
    /// `installed/`.** Both the move and the meta removal must be durable
    /// before a caller writes the first installed byte anywhere, because freeing
    /// the slot is what makes the approval single-use. With "retain the bundle"
    /// and "clear the pending slot" as two separate public calls, the only safe
    /// order is install, then clear (clearing first deletes the bytes about to
    /// be installed). That order has a crash window between approval and
    /// clearing in which `pending()` still reports the request, and a captured
    /// `deploy_response`, whose four signed fields (`action`, `bundle_sha256`,
    /// `request_id`, `serial`) are all unchanged, still matches it. Doing both
    /// steps in one call removes the window. A public `retain_installed` kept
    /// beside this method, documented as "do not use alone", reopened the same
    /// window through public API alone, so it was removed. The private `retain`
    /// helper this method calls, and the `compile_fail` example below, show
    /// that no such public method remains.
    ///
    /// ```compile_fail
    /// use tunel_updated::store::{Store, StagedMeta};
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let store = Store::open(dir.path()).unwrap();
    /// let bundle_path = dir.path().join("incoming.bundle");
    /// std::fs::write(&bundle_path, b"bytes").unwrap();
    /// store.record_stage(StagedMeta {
    ///     request_id: "req".to_string(),
    ///     sha256: "a".repeat(64),
    ///     targets: vec![],
    ///     staged_at: 0,
    ///     expires_at: 0,
    ///     provenance: String::new(),
    ///     claimed_commit: None,
    ///     claimed_summary: None,
    /// }, &bundle_path).unwrap();
    ///
    /// // This is the sequence that reproduces, against an earlier
    /// // version of this module: retain the bundle directly while
    /// // its `.meta` is still sitting in `staged/`, leaving `pending()`
    /// // reporting the request live even though `installed/1.bundle`
    /// // already holds the bytes. It no longer compiles, because
    /// // `retain_installed` no longer exists on `Store` at all — this
    /// // `consume_pending` method is the only public way to do this now.
    /// store.retain_installed(1, &bundle_path).unwrap();
    /// assert!(store.pending().is_some()); // <- what the window let through
    /// ```
    ///
    /// Fails, rather than guessing, in three cases: no stage is pending; more
    /// than one `.meta` file exists (the same refusal as [`Self::pending`],
    /// for the same reason); or a `.meta` names a `request_id` whose `.bundle`
    /// this call cannot find or move, which is what a crash inside an earlier
    /// call to this method leaves. This method does not repair that state. The
    /// stale `.meta` still occupies the slot for [`Self::record_stage`]'s
    /// on-disk check, and [`Self::clear_pending`] clears it when a desk command
    /// or a sweep abandons the request. The bundle is always moved before the
    /// meta is removed, so that crash state is always "bundle moved, meta still
    /// present", never the reverse. The reverse would be an approval consumed
    /// with nothing durable to install from.
    pub fn consume_pending(&self, serial: u64) -> anyhow::Result<(StagedMeta, RetainedBundle)> {
        let paths = self.staged_meta_paths()?;
        let meta_path = match paths.as_slice() {
            [] => anyhow::bail!("no pending stage to consume"),
            [only] => only.clone(),
            many => anyhow::bail!(
                "{} pending meta files; cannot tell which one to consume",
                many.len()
            ),
        };
        let text = fs::read_to_string(&meta_path)?;
        let meta: StagedMeta = serde_json::from_str(&text)?;
        // Checked again on the way out, as `record_stage` checks it on the way
        // in, because the `.meta` file on disk may have been changed between the
        // two calls.
        require_safe_component(&meta.request_id)?;
        let bundle_path = self
            .root
            .join(STAGED_DIR)
            .join(bundle_name(&meta.request_id));
        let dest = self.retain(serial, &bundle_path).map_err(|e| {
            anyhow::anyhow!(
                "pending stage {}'s bundle could not be moved into installed/: {e}",
                meta.request_id
            )
        })?;
        fs::remove_file(&meta_path)?;
        Ok((meta, RetainedBundle { path: dest, serial }))
    }

    /// Mints the next install serial, durably, and returns it. The first call on
    /// any store returns `1`. `0` means nothing has ever been installed.
    ///
    /// Returns `Result` instead of panicking. A `serial` file holding
    /// `not-a-number`, `ENOSPC`, a read-only remount and `u64` overflow all
    /// reach this code, and a panic in any of them would stop the root daemon
    /// that carries the phone's whole approval channel. A panic is right only
    /// when continuing would use wrong state (a repeated serial, for example),
    /// not for every I/O failure. The caller decides what an unreadable serial
    /// counter means for a running daemon.
    pub fn next_serial(&self) -> anyhow::Result<u64> {
        let next = self.peek_next_serial()?;
        write_atomic(&self.root.join(SERIAL_FILE), &next.to_string())?;
        Ok(next)
    }

    /// The serial [`Self::next_serial`] would mint now, without minting it. It
    /// reads the same counter file and applies the same arithmetic, but never
    /// writes, so any number of calls, including from a path that then refuses
    /// the request, leaves the counter unchanged.
    ///
    /// A verifier checks a phone's claimed `serial` against this value, read
    /// from the counter file [`Self::next_serial`] reads. `next_serial` is
    /// unsuitable for that because it writes: a verification that ends in a
    /// refusal (a forged signature, an expired stage) must not use up a serial.
    pub fn peek_next_serial(&self) -> anyhow::Result<u64> {
        let current = self.read_serial_counter()?;
        current
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("install serial counter overflowed"))
    }

    /// The counter's current value, `0` when nothing has been minted. Shared by
    /// [`Self::next_serial`] and [`Self::peek_next_serial`] so both read it the
    /// same way.
    fn read_serial_counter(&self) -> anyhow::Result<u64> {
        let path = self.root.join(SERIAL_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => text
                .trim()
                .parse()
                .map_err(|e| anyhow::anyhow!("serial file does not hold a number: {e}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    /// Appends one line to `log.jsonl`. The file is opened with `create(true)`
    /// and `append(true)`, never `truncate(true)`: every earlier line must
    /// remain, and a truncating open would pass every test that checks only the
    /// last write.
    ///
    /// **The JSON and its trailing newline are written in one `write_all`
    /// call.** Written as two calls, two concurrent `append_log` calls on one
    /// open `Store` (an `Arc` shared by a server's tasks) interleaved into one
    /// unparseable line in 3 of 40 runs. [`Self::log_entries`] skips lines it
    /// cannot parse, so that run's `Approved` entry disappeared from the log.
    /// `O_APPEND` makes a single write atomic on a local filesystem, and two
    /// writes give another writer's append a place to land in between. This
    /// does not replace [`Store::with_log_gate`]: it keeps two entries' bytes
    /// apart, and the gate orders the check-then-write sequences that read and
    /// append entries.
    pub fn append_log(&self, entry: LogEntry) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(LOG_FILE))?;
        file.write_all(line.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    /// Every line of `log.jsonl` this store can parse, in append order. It is
    /// public because `Store`'s fields are private and code outside this crate
    /// has no other way to read `log.jsonl`.
    ///
    /// A line that fails to parse is skipped, not fatal to the whole read.
    /// `append_log` writes each entry in one `write_all` call, which stops two
    /// complete concurrent appends from interleaving, but a crash during the
    /// write or a full disk can still leave a torn final line. Failing the
    /// whole read on that line would make the record of every install this
    /// machine has performed unreadable because of its newest and least
    /// reliable line. [`Self::pinned_signers`] skips what it cannot read for the
    /// same reason.
    pub fn log_entries(&self) -> anyhow::Result<Vec<LogEntry>> {
        let path = self.root.join(LOG_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        Ok(text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<LogEntry>(l).ok())
            .collect())
    }

    /// Moves `src` into `installed/<serial>.bundle`. The destination is checked
    /// with [`fs::symlink_metadata`], not [`Path::exists`]: `exists` follows a
    /// symlink and returns `false` for a dangling one, so [`fs::rename`] would
    /// replace a dangling link at the destination instead of the call being
    /// refused. An occupied serial is refused because [`fs::rename`] replaces
    /// its destination without error on POSIX, and a serial minted twice would
    /// destroy the retained copy of what the earlier serial installed.
    ///
    /// **Private on purpose.** A public `retain_installed(serial, bundle_path)`
    /// beside [`Self::consume_pending`] reopened the replay window
    /// `consume_pending` closes, using only public API: stage a bundle, retain
    /// it directly, and `pending()` still reports the request while
    /// `installed/<serial>.bundle` holds the bytes. As a private method, no
    /// `pub` function on `Store` can move a bundle into `installed/` without
    /// freeing the slot in the same call. See the `compile_fail` doctest on
    /// [`Self::consume_pending`]. This method's own test (an overwrite is
    /// refused) is in the `tests` module at the end of this file, because an
    /// integration test in `tests/` cannot reach it.
    fn retain(&self, serial: u64, src: &Path) -> anyhow::Result<PathBuf> {
        let dest = self
            .root
            .join(INSTALLED_DIR)
            .join(format!("{serial}.bundle"));
        if fs::symlink_metadata(&dest).is_ok() {
            anyhow::bail!(
                "serial {serial} already has a retained bundle; refusing to overwrite it"
            );
        }
        place_file(src, &dest)?;
        Ok(dest)
    }

    /// Whether `watchdog.json` exists, parseable or not. The one-at-a-time
    /// refusals ([`Self::record_stage`], and the approval path in `crate::card`)
    /// read this rather than a parsed value, for the same reason
    /// [`Self::record_stage`] reads `.meta` files rather than [`Self::pending`]:
    /// a file this store cannot parse still occupies the slot.
    pub fn watchdog_state_exists(&self) -> bool {
        fs::symlink_metadata(self.root.join(WATCHDOG_FILE)).is_ok()
    }

    /// The parsed `watchdog.json`, `None` when there is none.
    pub fn watchdog_state(&self) -> anyhow::Result<Option<WatchdogState>> {
        read_json_file(&self.root.join(WATCHDOG_FILE))
    }

    /// Replaces `watchdog.json` atomically.
    pub fn write_watchdog_state(&self, state: &WatchdogState) -> anyhow::Result<()> {
        write_atomic(
            &self.root.join(WATCHDOG_FILE),
            &serde_json::to_string_pretty(state)?,
        )
    }

    /// Removes `watchdog.json`. Idempotent.
    pub fn remove_watchdog_state(&self) -> anyhow::Result<()> {
        remove_durably(&self.root.join(WATCHDOG_FILE))
    }

    /// The parsed `rollback-failed.json`, `None` when there is none.
    pub fn rollback_failed_flag(&self) -> anyhow::Result<Option<RollbackFailedFlag>> {
        read_json_file(&self.root.join(ROLLBACK_FAILED_FILE))
    }

    /// Writes `rollback-failed.json` atomically.
    pub fn write_rollback_failed_flag(&self, flag: &RollbackFailedFlag) -> anyhow::Result<()> {
        write_atomic(
            &self.root.join(ROLLBACK_FAILED_FILE),
            &serde_json::to_string_pretty(flag)?,
        )
    }

    /// Removes `rollback-failed.json`. Idempotent.
    pub fn remove_rollback_failed_flag(&self) -> anyhow::Result<()> {
        remove_durably(&self.root.join(ROLLBACK_FAILED_FILE))
    }

    /// Where the live build is copied aside (`previous/`).
    pub fn previous_dir(&self) -> PathBuf {
        self.root.join(PREVIOUS_DIR)
    }
}

/// Proof that a path is `installed/<serial>.bundle` because this module put
/// it there. When `crate::install::InstallTargets` carried a plain `PathBuf`
/// for the bundle to install from, a caller could point it at
/// `staged/<request_id>.bundle` and never call [`Store::consume_pending`]:
/// the install then used an approval that was never spent, `installed/` stayed
/// empty, and `store.pending()` still reported the request (reproduced).
/// That is the bypass the `compile_fail` doctest on
/// [`Store::consume_pending`] closes at the method level ("retain the bundle
/// without freeing the slot"), repeated one level up in `install.rs`.
///
/// **Both fields are private, and [`Store::consume_pending`] is the only
/// constructor**, based on this store's filesystem state, never on a
/// caller's claim about a path.
/// `crate::install::InstallTargets::quarantine_bundle` holds this type
/// rather than a `PathBuf`, so installing from `staged/`, or from any path
/// this module did not produce, is a compile error rather than a runtime
/// check a future caller could leave out.
///
/// ```compile_fail
/// use tunel_updated::store::RetainedBundle;
/// use std::path::PathBuf;
///
/// // Both fields are private and this module exposes no public
/// // constructor besides `Store::consume_pending` — a caller cannot mint
/// // one naming an arbitrary path (in particular, a `staged/` one) even by
/// // mistake.
/// let forged = RetainedBundle {
///     path: PathBuf::from("staged/some-request.bundle"),
///     serial: 1,
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedBundle {
    path: PathBuf,
    serial: u64,
}

impl RetainedBundle {
    /// Where the retained bundle's bytes are: always
    /// `installed/<serial>.bundle` for this value's [`Self::serial`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The serial this bundle is retained under: the serial
    /// [`Store::consume_pending`] was called with, which is the serial actually
    /// installed. It can differ from the serial in a caller's
    /// [`crate::verify::VerifiedDeploy`] (see that type's doc comment on the gap
    /// between a peeked and a minted serial). A caller building an install plan
    /// should use this value.
    pub fn serial(&self) -> u64 {
        self.serial
    }
}

/// Reads every `*.pub` file directly inside `dir` into a [`SignerKey`],
/// skipping any entry this process cannot read or whose name is not
/// `<fingerprint>.pub`. [`Store::pinned_signers`] is the only caller.
fn read_pub_dir(dir: &Path) -> Vec<SignerKey> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pub") {
            continue;
        }
        let Some(fingerprint) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        out.push(SignerKey {
            fingerprint: fingerprint.to_string(),
            public_key: contents.trim().to_string(),
        });
    }
    out
}

/// An eight-character hex fingerprint computed from a public key's text: the
/// first four bytes of its SHA-256 digest, the width the operator compares
/// by eye at the desk. See [`Store::trust_candidate`] for why it is computed
/// rather than passed in.
///
/// Four bytes (32 bits) is the width of the desk comparison, not a strength
/// chosen here. A deliberate search for a second key matching a specific
/// pinned fingerprint at this width is within reach of ordinary hardware.
/// Widening it changes what the operator compares at the desk, which is a
/// product decision, not one this store makes.
fn fingerprint_of(public_key: &str) -> String {
    let digest = Sha256::digest(public_key.as_bytes());
    hex::encode(&digest[..4])
}

/// Refuses `key_text` unless it decodes as a well-formed, non-weak ed25519
/// public key. Called only from [`Store::promote_candidate`], the one place
/// this module parses key material (see that method's doc comment). A key
/// that is not a valid curve point is refused too: no real signature can
/// ever verify against it, and refusing it when it is pinned is better than
/// pinning it and refusing every later verification.
fn reject_weak_signer_key(key_text: &str) -> anyhow::Result<()> {
    let normalized = normalize_sign_pub(key_text)
        .ok_or_else(|| anyhow::anyhow!("candidate key is not 64 lowercase hex characters"))?;
    let bytes = hex::decode(&normalized)?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("candidate key is not 32 bytes"))?;
    let key = VerifyingKey::from_bytes(&bytes)
        .map_err(|e| anyhow::anyhow!("candidate key is not a valid ed25519 point: {e}"))?;
    if key.is_weak() {
        anyhow::bail!(
            "candidate key is a small-order (\"weak\") point; refusing to pin it, \
             since it can be used to forge a signature valid for almost any message"
        );
    }
    Ok(())
}

fn pub_name(fingerprint: &str) -> String {
    format!("{fingerprint}.pub")
}

fn bundle_name(request_id: &str) -> String {
    format!("{request_id}.bundle")
}

fn meta_name(request_id: &str) -> String {
    format!("{request_id}.meta")
}

/// Refuses anything that is not a safe single path component: non-empty,
/// every character ASCII alphanumeric, `-` or `_`. That covers plain hex, a
/// hyphenated UUID, and any key fingerprint in either form. `.` is excluded,
/// so no allowed string can be `.` or `..`. Every value this module turns
/// into a filename (a `request_id`, a signer `fingerprint`) passes through
/// this check, even though trusted code mints both. As
/// `crates/tunel-cp/src/browse.rs`'s doc comment says, containment is
/// enforced where a string becomes a path, whatever is assumed about the
/// caller.
fn require_safe_component(s: &str) -> anyhow::Result<()> {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Ok(());
    }
    anyhow::bail!("not a safe path component: {s:?}")
}

/// Moves `src` to `dest`, using an atomic rename and falling back to copy
/// then remove when the two are on different filesystems (`EXDEV`), because
/// the store root and a caller's temporary directory may differ. The
/// fallback fsyncs the destination before removing the source, so a crash
/// between the two always leaves at least one complete copy. Both paths then
/// fsync the affected directories ([`fsync_parent_dir`]), so the move itself
/// survives a crash, not only the bytes.
fn place_file(src: &Path, dest: &Path) -> anyhow::Result<()> {
    match fs::rename(src, dest) {
        Ok(()) => {
            set_file_private(dest)?;
            fsync_parent_dir(dest)?;
            return Ok(());
        }
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
        Err(e) => return Err(e.into()),
    }
    // Every failure inside `copy_across_devices` (the read, the write, either
    // fsync, the final unlink of `src`) is followed by a best-effort removal
    // of `dest` before the error is returned. Otherwise a partial `.bundle`
    // would stay in `staged/`, where the occupancy check
    // ([`Store::any_pending_meta_exists`]) reads only `.meta` files and so
    // never notices it, and nothing would remove it. In production `/tmp`
    // (the stager's scratch directory) is a tmpfs and the store root is not,
    // so this `EXDEV` path is the normal one, and a full disk or a stager
    // disconnecting during an upload reaches this error path. With the
    // removal, no path through `record_stage` (the only production caller
    // that reaches a real `EXDEV`) returns `Err` with a partial bundle left
    // behind. [`Store::sweep_orphaned_bundles`] covers a hard kill or power
    // loss between two of `copy_across_devices`'s steps, when no cleanup code
    // runs.
    if let Err(e) = copy_across_devices(src, dest) {
        let _ = fs::remove_file(dest);
        return Err(e);
    }
    Ok(())
}

/// The copying part of [`place_file`]'s cross-filesystem fallback. It is a
/// separate function so [`place_file`] can clean up after every failure in
/// it from one place.
fn copy_across_devices(src: &Path, dest: &Path) -> anyhow::Result<()> {
    let mut src_file = File::open(src)?;
    let mut dest_file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(dest)?
    };
    io::copy(&mut src_file, &mut dest_file)?;
    dest_file.sync_all()?;
    drop(src_file);
    fsync_parent_dir(dest)?;
    fs::remove_file(src)?;
    fsync_parent_dir(src)?;
    Ok(())
}

/// Replaces `path`'s contents with `text`, atomically and owner-only, as
/// `crates/tunel-cp/src/lockfile.rs::write_replacing` does. It is a local
/// copy because this root-owned crate does not depend on `tunel-cp`, which
/// runs as the operator. Unlike that function, this one also fsyncs the
/// parent directory after the rename: an `fsync` on the temporary file makes
/// only its bytes durable, and the directory entry the rename creates or
/// changes needs its own fsync to survive a crash. `serial` and every staged
/// `.meta` file are written here.
fn write_atomic(path: &Path, text: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let suffix: u32 = std::process::id();
    let tmp = path.with_extension(format!("tmp{suffix}"));
    let write = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    fs::rename(&tmp, path)?;
    fsync_parent_dir(path)?;
    Ok(())
}

/// Reads and parses a JSON file this store wrote, `None` when it is absent.
/// A file that exists but does not parse is an error, never `None`: "cannot
/// tell what is here" is not "nothing is here".
fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| anyhow::anyhow!("{} does not parse: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Removes `path` if it is there, then fsyncs its directory so the removal
/// itself survives a crash. Absent is success.
fn remove_durably(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    fsync_parent_dir(path)?;
    Ok(())
}

/// Fsyncs the directory containing `path`. An `fsync` on a file makes only
/// that file's data and metadata durable. The directory entry that a rename
/// or a file creation adds or changes needs its own fsync for the operation
/// itself to survive a crash. Without it, `serial` can revert to an earlier
/// value after power loss even though the write that advanced it called
/// `sync_all`, and a `consume_pending` move can be undone although the moved
/// file's data is on disk.
fn fsync_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Sets `path`'s mode to `0700` (owner-only, with the execute bit for
/// traversal) for a **directory** this store creates. Never call this on a
/// file: see [`set_file_private`].
fn set_dir_private(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o700)) {
        // Not returned as `Err`: every caller creates `path` itself just before
        // this call (`Store::prepare_layout`), so a failure here is an anomaly,
        // not a reason to stop startup. It must still be logged. This directory
        // can hold pinned signer keys (`signers/`) or candidates awaiting the
        // desk's comparison (`candidates/`), and a wider mode than intended is
        // the kind of defect `narrow_socket_group` (`main.rs`) also logs.
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "could not set this directory to 0700; it may be more permissive than intended"
        );
    }
    Ok(())
}

/// Sets `path`'s mode to `0600` (owner-only, no execute bit) for a **file**.
/// A staged `.bundle` holds unverified bytes that are never meant to run, so
/// it must not get the `0700` mode [`set_dir_private`] gives a directory.
fn set_file_private(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Holds the lock while it exists: `flock` is released when the last
/// descriptor for the open file description closes, which dropping this
/// does. The same design as `crates/tunel-cp/src/lockfile.rs::FileLock`,
/// kept local for the reason [`write_atomic`]'s doc comment gives.
struct FileLock {
    _file: File,
}

impl FileLock {
    fn acquire(path: &Path) -> anyhow::Result<Self> {
        let file = Self::open_lock_file(path)?;
        // SAFETY: `file` owns a valid descriptor for the duration of the
        // call, and the call blocks rather than touching memory beyond it.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            anyhow::bail!("could not lock {}: {err}", path.display());
        }
        Ok(Self { _file: file })
    }

    /// Like [`Self::acquire`], but never blocks. `Ok(None)` means another holder
    /// has the lock, and every other failure is still `Err`. Used by
    /// [`Store::try_open`], whose doc comment says why a caller needs the
    /// distinction.
    fn try_acquire(path: &Path) -> anyhow::Result<Option<Self>> {
        let file = Self::open_lock_file(path)?;
        // SAFETY: as in `acquire`. `LOCK_NB` changes only whether the call
        // blocks, not what memory it touches.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(Some(Self { _file: file }));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Ok(None); // held by another process right now — not a fault
        }
        Err(err).map_err(|e: io::Error| anyhow::anyhow!("could not lock {}: {e}", path.display()))
    }

    fn open_lock_file(path: &Path) -> anyhow::Result<File> {
        use std::os::unix::fs::OpenOptionsExt as _;
        Ok(OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?)
    }
}

// `Store::retain` is private (see its doc comment and the note on
// `Store::consume_pending`), and an integration test under `tests/`
// reaches only `pub` items, so its tests are here.

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        (dir, store)
    }

    /// A valid ed25519 public key, so `promote_candidate`'s weak-point check
    /// passes.
    fn pinned(store: &Store) -> String {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let fingerprint = store
            .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
            .unwrap();
        store.promote_candidate(&fingerprint).unwrap();
        fingerprint
    }

    /// Property: `untrust_signer` takes a pinned key out of the set every
    /// verifier reads.
    ///
    /// Mutation: make `untrust_signer` return `Ok(())` without removing the
    /// file. Run: the key is still listed and the assertion fails.
    #[test]
    fn untrust_removes_a_pinned_signer() {
        let (_dir, store) = temp_store();
        let fingerprint = pinned(&store);
        assert_eq!(store.pinned_signers().len(), 1);
        store.untrust_signer(&fingerprint).unwrap();
        assert!(store.pinned_signers().is_empty());
    }

    /// Property: a fingerprint is matched in full. A prefix of a pinned
    /// fingerprint, or one nothing is pinned under, is refused and removes
    /// nothing.
    ///
    /// Mutation: in `untrust_signer`, remove every signer whose fingerprint
    /// starts with the argument. Run: the prefix call returns `Ok` and the
    /// key is gone, so both assertions fail.
    #[test]
    fn untrust_refuses_an_unknown_or_prefix_fingerprint() {
        let (_dir, store) = temp_store();
        let fingerprint = pinned(&store);
        assert!(store.untrust_signer(&fingerprint[..4]).is_err());
        assert!(store.untrust_signer("0000ffff").is_err());
        assert!(store.untrust_signer("../signers").is_err());
        assert_eq!(store.pinned_signers().len(), 1);
    }

    /// Property: root entries are ordinary log lines. They append and read back
    /// with an empty `sha256` and the request in `detail`.
    #[test]
    fn root_log_lines_round_trip() {
        let (_dir, store) = temp_store();
        for event in [
            LogEvent::RootRan,
            LogEvent::RootDeclined,
            LogEvent::RootRefused,
        ] {
            store
                .append_log(LogEntry {
                    ts: 1,
                    event,
                    request_id: "r".to_string(),
                    sha256: String::new(),
                    serial: None,
                    sig: None,
                    detail: Some(r#"{"argv":["a"],"cwd":"/"}"#.to_string()),
                })
                .unwrap();
        }
        let entries = store.log_entries().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].event, LogEvent::RootRan);
        assert_eq!(entries[2].event, LogEvent::RootRefused);
    }

    #[test]
    fn retain_refuses_to_overwrite_an_existing_serial() {
        let (dir, store) = temp_store();
        let scratch = tempfile::tempdir().expect("scratch tempdir");

        let b1 = scratch.path().join("one.bundle");
        fs::write(&b1, b"first-build").unwrap();
        store.retain(7, &b1).unwrap();

        let b2 = scratch.path().join("two.bundle");
        fs::write(&b2, b"second-build-different-bytes").unwrap();
        let result = store.retain(7, &b2);
        assert!(
            result.is_err(),
            "a second bundle must not silently replace the first at the same serial"
        );
        assert_eq!(
            fs::read(dir.path().join("installed").join("7.bundle")).unwrap(),
            b"first-build",
            "the original retained bundle must be untouched"
        );
    }
    // Mutation: remove the
    // `if fs::symlink_metadata(&dest).is_ok() { anyhow::bail!(...) }` guard
    // from `Store::retain`. Run: `cargo test -p tunel-updated --lib
    // store::tests::retain_refuses_to_overwrite_an_existing_serial`.
    // Observed: the second `store.retain(7, &b2)` call returned `Ok(..)` and
    // `installed/7.bundle` held `"second-build-different-bytes"` instead of
    // the original, and both assertions failed.

    #[test]
    fn retain_alone_does_not_free_the_pending_slot() {
        // Calling `retain` on the pending bundle moves the bytes into
        // `installed/` but leaves the `.meta`, the same window a public
        // `retain_installed` opened. `consume_pending` calls `retain` and then
        // removes the `.meta` in one call. This test shows that `retain` alone
        // still leaves the window open, which is why it must never be reachable
        // from outside this module.
        let (dir, store) = temp_store();
        let scratch = tempfile::tempdir().expect("scratch tempdir");

        let bytes_path = scratch.path().join("incoming.bundle");
        fs::write(&bytes_path, b"the-approved-bundle-bytes").unwrap();
        store
            .record_stage(
                StagedMeta {
                    request_id: "req-approved".to_string(),
                    sha256: "a".repeat(64),
                    targets: vec![],
                    staged_at: 0,
                    expires_at: 0,
                    provenance: String::new(),
                    claimed_commit: None,
                    claimed_summary: None,
                },
                &bytes_path,
            )
            .unwrap();

        let staged_bundle = dir.path().join("staged").join("req-approved.bundle");
        store.retain(1, &staged_bundle).unwrap();

        assert!(
            store.pending().is_some(),
            "retain alone must not free the slot — this is exactly the gap \
             consume_pending closes by doing both steps in one call"
        );
        assert!(dir.path().join("installed").join("1.bundle").exists());
    }
}

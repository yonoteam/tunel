//! The updater's own durable state: what is staged, what has been approved,
//! and what is installed.
//!
//! This is the daemon-and-CLI shared file the way `crates/tunel-cp/src/
//! registry.rs`'s doc comment describes: the desk ceremony (`tunel-updated
//! trust <fingerprint>`) runs as a separate one-shot process from the running
//! daemon, and this store's own directory is the only thing the two share.
//! [`Store::open`] therefore takes a whole-directory exclusive lock for its
//! lifetime, the same shape `Registry::load_or_create` does — a caller opens
//! it, performs one read-modify-write, and drops it, rather than holding one
//! `Store` for a process's entire lifetime while another writer waits behind
//! it.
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
//! `candidates/` is not named in the design proposal's layout table, which
//! lists only what a *trusted* signer needs; a submitted-but-unconfirmed key
//! still has to live somewhere durable between the `deploy_enroll` frame that
//! proposes it and the desk command that promotes it, and putting it beside
//! `signers/` under the same store keeps every signer-key file subject to the
//! same lock and the same root-only permissions. See [`Store::trust_candidate`].
//!
//! ## What this store actually guarantees about a `request_id`, and what it does not
//!
//! **What it guarantees:** there is at most one live stage at a time, checked
//! against the filesystem itself rather than an in-memory flag — see
//! [`Store::record_stage`] — and [`Store::consume_pending`] frees that slot
//! (removes its `.meta`) as part of the same call that hands a caller the
//! bytes to install, not after. So once `consume_pending` has run for a given
//! stage, nothing durable still says that request is pending, including after
//! a restart, because the check is against a file on disk, never against
//! anything a running process merely remembers.
//!
//! **What it does not guarantee, and whose job it actually is:**
//! [`Store::record_stage`] takes whatever `request_id` its caller hands it —
//! it does not track which ids have ever been used, only which one, if any,
//! is *currently* staged. A caller can re-stage under a `request_id` that was
//! already consumed, with entirely different bytes, and this store will
//! accept it; nothing here remembers that string was ever seen before. The
//! actual single-use property a phone's approval depends on — that a captured
//! or replayed `deploy_response` cannot be walked back onto some *other*
//! bundle by staging fresh bytes under the same id — rests entirely on
//! `request_id` being unpredictable, unguessable bits minted fresh by
//! `stage.rs`. That is a contract on this store's caller, not a property this
//! module enforces; a staging path that
//! ever mints a predictable or reused id would defeat this store's
//! at-most-one check without tripping anything in it.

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

/// Where a submitted signer's key sits before the desk trusts it, and where a
/// trusted one sits afterward. See the module doc comment.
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

/// The default age [`Store::sweep_orphaned_bundles`] requires before it will
/// remove an orphaned `staged/*.bundle`. Sized the same order as
/// `stage.rs::SCRATCH_STALE_AGE` for the same reason: comfortably longer
/// than any real `record_stage` call could take between moving a bundle
/// into place and writing its `.meta` beside it, so a bundle this old
/// cannot belong to a stage still being written.
pub const ORPHANED_BUNDLE_STALE_AGE: Duration = Duration::from_secs(300);

/// A pinned deploy-approval public key, read back from `signers/`.
///
/// `public_key` is carried as whatever bytes the file holds, verbatim
/// (trimmed of trailing newline only) — this module mostly does not parse or
/// interpret key material; that is the ceremony/verification code's job, on
/// whatever encoding it chooses to write. Keeping this store ignorant of the
/// encoding is what lets it hold a candidate key it cannot yet itself verify.
/// `Store::promote_candidate` is the one deliberate exception, refusing a
/// small-order ("weak") ed25519 point at the moment of pinning — see that
/// method's own doc comment for why a security-motivated exception belongs
/// there rather than nowhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerKey {
    pub fingerprint: String,
    pub public_key: String,
}

/// What `meta.json` inside a staged bundle claimed, plus everything the
/// updater itself determined while staging it.
///
/// Deliberately plain fields, not a wrapper around [`crate::bundle::
/// BundleManifest`]: that type's constructor is private on purpose (see its
/// own doc comment — its `sha256` is the value an operator's signature binds
/// to, and nothing outside `bundle.rs` may mint one). A caller builds a
/// `StagedMeta` by copying values out of a `BundleManifest` through its
/// accessors, never by trying to round-trip the manifest type itself through
/// this store.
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

/// One word in the append-only log: which of the four transitions the design
/// proposal names for `log.jsonl` a [`LogEntry`] records, plus [`Self::
/// Refused`], added because a probe against the deploy-approval channel
/// left no durable trace at all — see
/// `crates/tunel-updated/src/verify.rs`'s module doc for what a `Refused`
/// entry carries and why every refusal writes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogEvent {
    Staged,
    Approved,
    /// Written once, immediately before the first byte of an approved
    /// install is written to a real target — before either binary is
    /// touched, not after. Its whole purpose is to make a crash mid-install
    /// distinguishable from "never started": without it, the only durable
    /// trace of an install was [`Self::Installed`], written only once every
    /// binary and the whole `pwa/` tree had already been switched over, so a
    /// crash between two binaries left a mixed, half-installed set with
    /// *zero* trace in `log.jsonl` — indistinguishable from an approval that
    /// was never acted on at all. See `crate::install`'s module doc.
    Installing,
    Installed,
    RolledBack,
    Refused,
    /// Written when every real install step succeeded (`Installed` is
    /// already on record for the same serial) but the final `tunneld`
    /// restart itself failed — added because, without it, the log read
    /// `Approved,
    /// Installing, Installed`, byte-identical to a fully clean install, and
    /// a reconnecting `tunneld` (or the desk `list` command) had no way to
    /// tell the two apart. `crate::card::run_response` is the only writer,
    /// and it also pushes a corrected `DeployResult` over the still-live
    /// connection the moment the restart fails — this entry is what makes
    /// that correction durable across a reconnect too. No longer written:
    /// a failed restart now leads to a rollback (`crate::watchdog`). Kept
    /// so a log written by an earlier updater still parses and replays.
    RestartFailed,
    /// A rollback was attempted and did not put the previous build back.
    /// Written by `crate::watchdog` only after `rollback-failed.json`, so a
    /// crash between the two cannot lose the failure.
    RollbackFailed,
    /// An approved root command ran; `detail` carries its exit status. The
    /// root lines carry no bundle: `sha256` is empty and `detail` holds JSON
    /// (`crate::root`). Only what follows an operator's action on the phone
    /// is written: a request, an expiry and a withdrawal go to tracing.
    RootRan,
    RootDeclined,
    /// A root approval was refused; `detail` says why.
    RootRefused,
}

/// Which half of a guarded install `watchdog.json` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogPhase {
    /// Files are being replaced or the daemons restarted. An updater that
    /// starts and finds this rolls back at once.
    Installing,
    /// Both restarts returned; a device's commit is awaited until
    /// [`WatchdogState::deadline_ms`].
    Awaiting,
}

/// The contents of `watchdog.json`, the single authority on whether an
/// install is still being guarded. See `crate::watchdog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogState {
    pub request_id: String,
    pub serial: u64,
    /// The approved bundle's hash, carried so every log line the watchdog
    /// appends for this install names the same bytes `Approved` did.
    pub sha256: String,
    /// The build id the install carries (`tunel-shell-<12 hex>`), when one
    /// could be read. A device commits only from this build.
    #[serde(default)]
    pub candidate_build: Option<String>,
    pub phase: WatchdogPhase,
    /// Wall-clock milliseconds after which an `awaiting` install rolls
    /// back. Absent while `installing`. Written once, when the phase moves,
    /// so a restart neither forgets nor extends it.
    #[serde(default)]
    pub deadline_ms: Option<u64>,
}

/// The contents of `rollback-failed.json`: which deploy's rollback failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackFailedFlag {
    pub request_id: String,
    pub serial: u64,
    /// The `detail` the matching `RollbackFailed` line carries, so a
    /// restart that finds the flag but not the line can append the same one.
    #[serde(default)]
    pub detail: Option<String>,
}

/// One line of `log.jsonl`. `serial` and `sig` are absent for a [`LogEvent::
/// Staged`] entry — nothing has been approved or installed yet at that point,
/// so there is no serial minted and no signature to carry — and present from
/// [`LogEvent::Approved`] onward.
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
/// value lives — see the module doc comment for why, and for the rule that a
/// caller opens one of these per logical operation rather than for a whole
/// process's lifetime.
///
/// **`.lock`'s `flock` serializes across *processes*, never within one.**
/// `Store::open` acquires it once and holds it for this value's whole
/// lifetime, so two calls that share one already-open `Store` — the ordinary
/// shape of an `Arc<Store>` handed to every task on an async server — run
/// fully concurrently as far as `flock` is concerned. [`Self::log_gate`] is
/// the in-process critical section that closes the gap `flock` leaves: a real
/// two-thread race against `verify_deploy`'s check-then-write returned `Ok`
/// to both callers every time it was tried before this field existed, and in
/// some runs `append_log`'s (now-fixed) two-syscall write let the two
/// concurrent appends interleave into an unparseable line, silently erasing
/// the one-shot marker `log_entries` was supposed to find on the next call.
/// See [`Self::with_log_gate`] and `verify.rs`'s module doc for the full
/// account.
pub struct Store {
    root: PathBuf,
    _lock: FileLock,
    log_gate: Mutex<()>,
}

impl Store {
    /// Opens the store at `root`, creating its directory layout if this is
    /// the first time, and blocking until any other holder (this process or
    /// another) releases the lock.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        Self::prepare_layout(root)?;
        let lock = FileLock::acquire(&root.join(LOCK_FILE))?;
        Ok(Self::from_parts(root, lock))
    }

    /// Like [`Self::open`], but never blocks waiting for the lock:
    /// `Ok(None)` means another process already holds it, right now,
    /// distinguished from every other failure (still `Err`).
    ///
    /// Exists because [`Self::open`]'s blocking wait is the wrong choice for
    /// two real call sites this store cannot itself see: a one-shot desk
    /// command (`tunel-updated trust`/`list`) that ends up needing to open
    /// the store directly — only because nothing answered on `card::admin`'s
    /// `admin.sock` at all — must not then hang indefinitely if the reason
    /// nothing answered turns out to be "the daemon is up and mid-startup,
    /// already holding this very lock, and simply hasn't bound that socket
    /// yet"; and the daemon's own `run` startup must not silently block
    /// forever if a second copy of itself is already running, which is
    /// indistinguishable from a hang with no output at all. Both want the
    /// same thing this method gives directly: try, and if someone else has
    /// it, say so and let the caller decide, rather than wait.
    pub fn try_open(root: &Path) -> anyhow::Result<Option<Self>> {
        Self::prepare_layout(root)?;
        match FileLock::try_acquire(&root.join(LOCK_FILE))? {
            Some(lock) => Ok(Some(Self::from_parts(root, lock))),
            None => Ok(None),
        }
    }

    /// The directory-layout half of [`Self::open`]/[`Self::try_open`],
    /// shared so the two can never drift into creating the layout two
    /// different ways.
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

    /// This store's own root directory — read-only, and the only thing a
    /// caller may do with it is join a path back onto it (e.g. to list
    /// `candidates/` for an audit display, `crate::admin::audit_text`'s own
    /// use). Added so a caller does not have to duplicate this crate's own
    /// layout knowledge (`store_root.join("candidates")`) against a
    /// `store_root` threaded through separately from the `Store` itself —
    /// two paths built that way can drift into using different filtering
    /// rules for the same directory. A single accessor removes the second, separately
    /// threaded copy of the root path this could drift against.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Runs `f` with this `Store`'s in-process log gate held, serializing it
    /// against every other call that also goes through this gate on the same
    /// open `Store` — see the struct's own doc comment for the race this
    /// closes. `f` should do only what it needs to and return; holding the
    /// gate across slow, unrelated I/O (reading a large staged bundle, say)
    /// would stall every other gated caller sharing this `Store` for no
    /// reason connected to what the gate actually protects.
    ///
    /// Poisoning is recovered from (`unwrap_or_else(|e| e.into_inner())`),
    /// the same posture `stage.rs`'s own gate takes and for the same
    /// reason: the data behind this gate is durable, on-disk state with no
    /// invariant a panic mid-`f` could leave worse than a permanently
    /// poisoned mutex would — a poisoned gate would be one panic away from
    /// refusing every future verification this process ever attempts.
    pub fn with_log_gate<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    // ------------------------------------------------------------ signers

    /// The trusted signer keys, best-effort: a directory that cannot be
    /// listed at all reports as empty, and an individual entry that cannot be
    /// read is skipped rather than failing every other entry alongside it.
    /// `pinned_signers` is read on every verification, so a single damaged
    /// file must not be able to take every other signer down with it — the
    /// desk ceremony that repairs a damaged key file is a separate, rarer
    /// path than the verification that reads this list.
    ///
    /// **An empty result must never be read by a caller as "no signers have
    /// been provisioned yet, so trust whichever key answers first."** It is
    /// indistinguishable here from "the directory could not be listed" and
    /// from "provisioning genuinely has not happened" — both fail the same
    /// way, on purpose, because a verifier that treated an I/O hiccup as
    /// "nothing pinned yet" would open exactly the bootstrap-trust hole the
    /// desk ceremony exists to close. `verify.rs`/`ceremony.rs` must treat
    /// an empty list as "nothing can verify right now," never as "anything
    /// may enroll."
    pub fn pinned_signers(&self) -> Vec<SignerKey> {
        read_pub_dir(&self.root.join(SIGNERS_DIR))
    }

    /// Records a submitted deploy-signing key as a *candidate*, not yet
    /// trusted, and returns the fingerprint it was filed under.
    ///
    /// The fingerprint is **derived from the key itself** — the first four
    /// bytes of its SHA-256 digest, hex-encoded to the same eight characters
    /// the design proposal's desk ceremony describes comparing by eye — never
    /// accepted as a separate argument. An earlier version took the
    /// fingerprint as a caller-supplied string independent of the key, which
    /// made the mismatch this exists to prevent representable at all:
    /// `trust_candidate("f00d", key_a)` followed by
    /// `trust_candidate("f00d", key_b)` silently overwrote the first
    /// submission, and a later `promote_candidate("f00d")` pinned whichever
    /// key arrived last — not the one the operator's terminal fingerprint
    /// matched. Deriving the fingerprint from the key makes two different
    /// keys land at two different paths by construction, so there is no
    /// shared filename for a second submission to collide onto short of an
    /// actual SHA-256 collision.
    ///
    /// Resubmitting the identical key is a no-op returning the same
    /// fingerprint. A *different* key whose derived fingerprint nonetheless
    /// collides with an existing candidate's is refused rather than silently
    /// overwriting it — this cannot be exercised with a real fixture (this
    /// module has no way to construct two inputs that collide under SHA-256),
    /// so it is unmeasured by this crate's own tests.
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

    /// Moves a candidate key into the pinned set. This is what `tunel-updated
    /// trust <fingerprint>` does after the desk has compared the fingerprint
    /// by eye; nothing about a candidate makes it trusted before this runs.
    ///
    /// **Refuses a small-order ("weak") ed25519 point.** This is the one
    /// deliberate exception to this module's general rule of not parsing key
    /// material (stated above, and still true of `trust_candidate`, which
    /// files a candidate under its fingerprint without ever decoding it as a
    /// curve point) — a weak-key check was added after pinning the identity
    /// point (`01` followed by 31 zero bytes) through this exact
    /// `trust_candidate` →
    /// `promote_candidate` path and then presented a fixed 64-byte constant
    /// (`01` followed by 63 zero bytes, decoded from base64) as `deploy_sig`:
    /// it verified against *any* message under the non-strict check `verify.
    /// rs` used at the time, with no secret involved and no signature
    /// actually computed. `verify.rs`'s switch to `verify_strict` (see that
    /// module) already closes this at the point a signature is checked, and
    /// this is the second, independent line of defense at the point a key is
    /// pinned in the first place — a weak key that is never pinned cannot be
    /// exploited by whatever the checking code does or fails to do later.
    /// The fingerprint an operator compares by eye at the desk is a SHA-256
    /// of the key and looks entirely ordinary for a weak key, so the desk
    /// ceremony's own visual check cannot be relied on to catch this; the
    /// refusal has to be mechanical.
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

    /// Removes a pinned signer key, so nothing it signs is trusted from now
    /// on. This is what `tunel-updated untrust <fingerprint>` does. The
    /// fingerprint must name a pinned key in full, the same discipline as
    /// [`Self::promote_candidate`]: a prefix names no file and is refused.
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

    // ------------------------------------------------------------- staging

    /// Moves `bytes_path` into quarantine as the pending stage and writes its
    /// metadata beside it, refusing if a stage is already pending.
    ///
    /// The at-most-one check is against the filesystem itself — whether any
    /// `staged/*.meta` file exists — not against [`Self::pending`]'s parsed
    /// answer, so a `.meta` file this store cannot parse still occupies the
    /// slot rather than silently allowing a second stage to land beside it.
    ///
    /// This does **not** check whether `meta.request_id` has ever been staged
    /// before. See the module doc comment: that is `stage.rs`'s contract to
    /// keep (mint unpredictable ids), not something this method can enforce
    /// from the string alone.
    pub fn record_stage(&self, meta: StagedMeta, bytes_path: &Path) -> anyhow::Result<()> {
        require_safe_component(&meta.request_id)?;
        if self.watchdog_state_exists() {
            // While an install is guarded, `previous/` holds the only copy of
            // the build a rollback would restore. A second install would
            // overwrite it, so nothing new may even be staged until the
            // guarded one is confirmed or rolled back.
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
            // The bundle bytes already moved; leaving them without a meta
            // file would look like a pending stage nothing can read. Best
            // effort cleanup so a failed stage leaves no half-written state
            // behind to trip the at-most-one check for a future attempt.
            let _ = fs::remove_file(&bundle_dest);
            return Err(e);
        }
        Ok(())
    }

    /// The current pending stage, if this store can find and parse exactly
    /// one. `None` when nothing is staged, when a `.meta` file exists but
    /// cannot be parsed, and — deliberately — when *more than one* `.meta`
    /// file is present: with two candidates this store cannot safely say
    /// which one a caller means, and picking the first one `read_dir` happens
    /// to yield would make the answer depend on filesystem iteration order
    /// rather than on anything meaningful. [`Self::record_stage`]'s own
    /// occupancy check treats every one of these same states as "still
    /// occupied," which is the safer answer for that call — a state this
    /// method reports as "nothing to show" still blocks a new stage from
    /// landing beside it.
    pub fn pending(&self) -> Option<StagedMeta> {
        let paths = self.staged_meta_paths().ok()?;
        let [only] = paths.as_slice() else {
            return None;
        };
        let text = fs::read_to_string(only).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Removes whatever is in `staged/`, bundle and meta alike. Idempotent —
    /// clearing an already-empty stage is not an error, since a caller
    /// racing an expiry sweep against a `cancel` frame should not have to
    /// tell the two apart.
    ///
    /// Reads each entry's own [`fs::symlink_metadata`], never
    /// [`Path::is_file`] — `is_file` follows a symlink and reports `false`
    /// for one that dangles, which an earlier version read as "nothing here"
    /// and silently left the dangling link in place while still returning
    /// `Ok(())`. That is the exact shape `crates/tunel-cp/src/browse.rs`'s
    /// own comment warns about: "cannot tell what is here" is never "nothing
    /// is here." A directory where only a file or a symlink is expected is
    /// refused outright rather than silently skipped — this method never
    /// returns `Ok` while the slot could still be occupied by something it
    /// declined to touch.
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

    /// Removes any `staged/*.bundle` whose matching `.meta` is missing and
    /// which has sat untouched for at least `stale_after` — the shape
    /// `place_file`'s cross-filesystem fallback used to leave behind on a
    /// failed copy (see that function's own doc comment). That path now
    /// cleans up after itself on every *returned* error, but nothing can
    /// run that cleanup if the process is killed or the machine loses power
    /// mid-copy — this sweep is the second, independent line of defense for
    /// exactly that case, the same relationship
    /// [`crate::stage::sweep_stale_scratch_files`] has to a scratch file a
    /// crashed connection never got to clean up itself (different files,
    /// different directory, same shape of problem).
    ///
    /// `stale_after` is a parameter rather than a fixed constant so a test
    /// can pass `Duration::ZERO` and sweep immediately, deterministically,
    /// without sleeping or forging a file's mtime; a real caller should pass
    /// [`ORPHANED_BUNDLE_STALE_AGE`]. The age gate exists for the same
    /// reason `stage.rs`'s scratch sweep has one: without it, a sweep
    /// running concurrently with a `record_stage` call in a *different*
    /// process — unlikely, since both would need this store's own lock, but
    /// not impossible if a caller opens two `Store`s in one process — could
    /// observe the brief window between `record_stage` moving the bundle
    /// into place and writing its `.meta` beside it, and remove a bundle
    /// nothing has actually abandoned.
    ///
    /// Best-effort and loud rather than fatal, matching
    /// `stage.rs::sweep_stale_scratch_files`'s own precedent: a directory
    /// that cannot be listed, or one entry that cannot be inspected or
    /// removed, is skipped rather than failing the whole sweep, since
    /// whatever calls this at startup must still be able to start. Returns
    /// how many files were actually removed.
    ///
    /// Called during updater startup before its service sockets are bound,
    /// matching the one startup call to
    /// [`crate::stage::serve_stage_with_config`]'s scratch sweep.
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
            // `symlink_metadata`, not `metadata`: the same reason
            // `clear_pending` reads it this way — a dangling symlink must
            // still be judged and removed on its own terms, never silently
            // skipped because following it fails.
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

    /// Every `.meta` file directly inside `staged/`, in whatever order
    /// `read_dir` happens to yield them — callers decide what zero, one, or
    /// more than one means for their own purpose. A missing `staged/`
    /// directory reports as empty rather than an error, the same as every
    /// other read here that treats "nothing has ever been staged" as an
    /// ordinary state rather than a fault.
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

    /// Consumes whatever stage is currently pending: moves its quarantined
    /// bundle into `installed/<serial>.bundle`, then removes its `.meta`, and
    /// returns the parsed [`StagedMeta`] plus the path the bytes now live at
    /// for a caller to install from.
    ///
    /// **This is the only public way to move a bundle out of `staged/` and
    /// into `installed/`.** The bundle move and the meta removal both have
    /// to be durable before a caller ever writes the first installed byte
    /// anywhere else, because freeing the slot is what makes the approval
    /// single-use — a version of this store that instead exposed "retain the
    /// bundle" and "clear the pending slot" as two separate *public* calls
    /// left only one safe order (install, *then* clear: clearing first
    /// deletes the very bytes about to be installed), and that order has a
    /// crash window between "approved" and "cleared" during which
    /// `pending()` still reports the request live and a captured
    /// `deploy_response` — whose four signed fields (`action`,
    /// `bundle_sha256`, `request_id`, `serial`) none of which had changed —
    /// still matched it. Folding both steps into one call removes the window
    /// by construction rather than by caller discipline; **an earlier
    /// version did exactly that, and left the finding only mitigated
    /// rather than closed** by also keeping a public `retain_installed`
    /// beside it, on the strength of a doc comment and a design ruling
    /// telling callers not to use it standalone — the identical window is
    /// reproducible through that second method just as easily, using
    /// nothing but public API. `retain_installed` is gone now; see the
    /// doc comment on the private
    /// `retain` helper this method calls, and the `compile_fail` example
    /// below, for what closing it for real looked like.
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
    /// Fails, rather than guessing or silently doing nothing useful, in three
    /// cases: no stage is pending; more than one `.meta` file is present
    /// (the same refusal [`Self::pending`] makes, for the same reason — this
    /// store cannot tell which one a caller means); and — the case a crash
    /// *inside a previous call to this method* leaves behind — a `.meta`
    /// names a `request_id` whose `.bundle` this call cannot find or move.
    /// That last state is not one this method repairs on its own: the stale
    /// `.meta` still occupies the slot exactly as [`Self::record_stage`]'s
    /// on-disk check reads it, and clearing it is
    /// [`Self::clear_pending`]'s job, run by whatever desk or sweep decides
    /// an unrecoverable request should be abandoned. Because the bundle is
    /// always moved *before* the meta is removed, that crash state always
    /// looks like "the bundle already left, the meta has not caught up," and
    /// never the reverse — the reverse would mean an approval was consumed
    /// with nothing durable to install from at all.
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
        // Defense in depth against a `.meta` this store did not itself just
        // write cleanly — the same posture `record_stage` takes on the way
        // in, taken again on the way out, since nothing prevents a `.meta`
        // file on disk from having been altered between the two calls.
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

    // -------------------------------------------------------------- serial

    /// Mints the next install serial, durably, and returns it. The first
    /// call any store ever makes returns `1` — `0` is reserved as "nothing
    /// has ever been installed."
    ///
    /// Returns `Result` rather than panicking on failure — reversed from this
    /// module's first submission, which read the brief's `-> u64` signature
    /// as license to `.expect()` internally. Verified during review: a
    /// `serial` file containing `not-a-number` is not the only way this can
    /// fail (`ENOSPC`, a read-only remount, `u64` overflow all reach the same
    /// code), and every one of them aborts the root daemon that owns the
    /// phone's whole approval channel over one stray byte. A panic is the
    /// right response only when the alternative is silently continuing with
    /// wrong state — a *repeated* serial, say — not whenever an I/O call can
    /// fail; returning `Err` lets whatever calls this decide what "the
    /// install serial counter is unreadable" should mean for a running
    /// daemon, which is not this module's decision to make unilaterally.
    pub fn next_serial(&self) -> anyhow::Result<u64> {
        let next = self.peek_next_serial()?;
        write_atomic(&self.root.join(SERIAL_FILE), &next.to_string())?;
        Ok(next)
    }

    /// The serial [`Self::next_serial`] would mint if called right now,
    /// without minting it: reads the same counter file and applies the same
    /// arithmetic, but never writes. Calling this any number of times —
    /// including zero, including from a path that goes on to refuse the
    /// request it was asked about — never advances the counter and never
    /// touches disk.
    ///
    /// This is what a verifier checks a phone's claimed `serial` against: the
    /// store's own current account of "what serial would this install become
    /// right now," read from the one counter file [`Self::next_serial`]
    /// itself reads, never a value invented separately from it. Exists
    /// because `next_serial`'s mutation is wrong for that purpose — a
    /// verification attempt that turns out to be a forged signature, an
    /// expired stage, or any other refusal must not have burned a serial
    /// number just by being asked about.
    pub fn peek_next_serial(&self) -> anyhow::Result<u64> {
        let current = self.read_serial_counter()?;
        current
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("install serial counter overflowed"))
    }

    /// The persistent counter's current raw value — `0` when nothing has
    /// ever been minted — shared by [`Self::next_serial`] and
    /// [`Self::peek_next_serial`] so the two can never read it two different
    /// ways.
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

    // ---------------------------------------------------------------- log

    /// Appends one line to `log.jsonl`. Opened with `create(true)` and
    /// `append(true)`, never `truncate(true)` — the whole reason this file
    /// exists is that every past line survives every later one, and a bug
    /// that swapped this for a truncating open would pass every test that
    /// only ever checks the *last* write.
    ///
    /// **The JSON and its trailing newline are written in one `write_all`
    /// call, not two.** An earlier version issued them as separate calls,
    /// and two concurrent `append_log` calls on one open `Store` (an
    /// ordinary shape once this store is shared as one
    /// `Arc` across a server's tasks) whose writes interleaved into a single
    /// unparseable physical line, in 3 of 40 rounds — and since [`Self::
    /// log_entries`] silently skips whatever it cannot parse, that round's
    /// `Approved` entry vanished from the log entirely, not merely landed out
    /// of order. A single `write_all` of the whole `line + "\n"` is what
    /// `O_APPEND` actually gives an atomicity guarantee over on a local
    /// filesystem — two separate calls are two separate chances for another
    /// writer's append to land in between. This alone does not replace
    /// [`Store::with_log_gate`]: two full, valid entries still need never to
    /// interleave with *each other's meaning* (the check-then-write race the
    /// gate exists for), only with each other's bytes.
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

    /// Every line of `log.jsonl` this store can parse, in the order they were
    /// appended. Not named by the brief's interface list, but required to
    /// make that list's own contract testable from outside this module:
    /// `Store`'s fields are private, so nothing beyond this crate can read
    /// `log.jsonl` any other way.
    ///
    /// A line that fails to parse is skipped, not fatal to the whole read.
    /// `append_log` writes an entry's JSON and its trailing newline in one
    /// `write_all` call now (see that method's own doc comment for why it
    /// was two, and what that cost), but a single `write_all` is not a
    /// guarantee a crash mid-syscall or a full disk cannot still produce a
    /// torn final line — only that two *concurrent, complete* appends can no
    /// longer interleave into one. Skipping what cannot be parsed, rather
    /// than failing outright, still matters for that narrower case. An
    /// earlier version collected into `Result<Vec<_>>` and let that one line
    /// fail the entire call, which would have made the append-only record of
    /// every install this machine has ever performed unreadable because of
    /// its single newest, least-trustworthy line — the opposite of what an
    /// audit log is for. [`Self::pinned_signers`] already skips what it
    /// cannot read for the same reason; this matches that posture rather
    /// than introducing a second one.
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

    // ----------------------------------------------------------- installed

    /// Moves `src` into `installed/<serial>.bundle`. Checked with
    /// [`fs::symlink_metadata`], not [`Path::exists`] — `exists` follows a
    /// symlink and answers `false` for a dangling one, which would let a
    /// stray dangling link at the destination path be silently overwritten
    /// by [`fs::rename`] rather than refused. Refusing an already-occupied
    /// serial matters beyond tidiness: a serial re-minted onto a slot that
    /// already holds a bundle would let [`fs::rename`] — which overwrites its
    /// destination without complaint on POSIX — silently destroy the
    /// retained record of what an earlier serial installed.
    ///
    /// **Private, and stays that way.** An earlier version kept a public
    /// `retain_installed(serial, bundle_path)` beside
    /// [`Self::consume_pending`], on a speculative "desk-driven re-retain
    /// after manual repair" rationale — no caller for that operation is
    /// named anywhere in this crate's plan, and its mere presence reopened
    /// the exact replayable window closed above: it is reproducible using
    /// only public API (`record_stage`, the old
    /// `retain_installed`, `pending()`) — stage a bundle, retain it directly,
    /// and observe `pending()` still reporting the request live while
    /// `installed/<serial>.bundle` already held the bytes. `consume_pending`
    /// was already the safe way to do this; the mistake was leaving a second,
    /// unsafe way standing beside it with nothing but a doc comment and a
    /// design-review ruling — neither of which a future `install.rs` author
    /// is guaranteed to have read — keeping the old order available. Making
    /// this method private removes the unsafe order from the public surface
    /// entirely rather than trusting a caller to avoid it: there is now no
    /// `pub` function on `Store` that can move a bundle into `installed/`
    /// without also freeing the slot in the same call. See the
    /// `compile_fail` doctest on [`Self::consume_pending`] and the
    /// in-module `tests` at the end of this file, which is where this
    /// method's own coverage (an overwrite must be refused) now lives, since
    /// an integration test in `tests/` can no longer reach it.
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

    // ------------------------------------------------------------ watchdog

    /// Whether `watchdog.json` is present at all — parseable or not. The
    /// one-at-a-time refusals ([`Self::record_stage`], and the approval
    /// path in `crate::card`) read this rather than a parsed answer, for the
    /// reason [`Self::record_stage`] reads `.meta` files rather than
    /// [`Self::pending`]: a file this store cannot parse still occupies the
    /// slot.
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

/// Proof that a specific path is `installed/<serial>.bundle` because *this
/// module* — not `crate::install`, not any other caller — put it there or
/// confirmed it is there right now. Exists to close a real containment
/// bypass reproducible against an earlier version of the install path:
/// `crate::install::InstallTargets` used to carry a bare `PathBuf`
/// for the bundle to install from, so nothing stopped a caller from
/// building one that pointed at `staged/<request_id>.bundle` directly —
/// never calling [`Store::consume_pending`] at all, installing an approval
/// that was never spent, with `installed/` left empty and `store.pending()`
/// still reporting the request live. The exact shape of the bypass this
/// crate's own `compile_fail` doctest on [`Store::consume_pending`] already
/// closed once, at the method level ("retain the bundle without freeing the
/// slot") — rebuilt one type up, at the *caller's* level, because nothing
/// stopped `install.rs` from holding a path to `staged/` instead of
/// `installed/` in the first place.
///
/// **Both fields are private, and this module is the only place a
/// [`RetainedBundle`] can be constructed at all** — [`Store::consume_pending`]
/// (a fresh approval, just spent) is the only constructor, gated on this
/// store's own filesystem state, never on a caller's claim about a path. `crate::install::InstallTargets::quarantine_bundle`
/// holds one of these rather than a `PathBuf` precisely so that installing
/// from `staged/` — or from anywhere this module did not itself just
/// verify — is a compile error, not a runtime check a future caller could
/// omit.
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
    /// Where the retained bundle's bytes sit — always
    /// `installed/<serial>.bundle` for this value's own [`Self::serial`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The serial this bundle is retained under. For a value from
    /// [`Store::consume_pending`], this is the serial that call actually
    /// used — the ground truth for what got installed, independent of
    /// whatever serial a caller's own [`crate::verify::VerifiedDeploy`]
    /// separately claims (see that type's doc comment on the gap between a
    /// peeked and a minted serial). A caller building an install plan
    /// should prefer this value over any serial carried alongside it.
    pub fn serial(&self) -> u64 {
        self.serial
    }
}

// --------------------------------------------------------------- helpers

/// Reads every `*.pub` file directly inside `dir` into a [`SignerKey`],
/// skipping any entry this process cannot read or whose name is not
/// `<fingerprint>.pub`. Shared by [`Store::pinned_signers`] — the only
/// current caller, but written as a free function because "list the `.pub`
/// files in a directory" is not otherwise a `Store`-specific operation.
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

/// An eight-character hex fingerprint derived from a public key's own bytes —
/// the first four bytes of its SHA-256 digest — matching the width the
/// design proposal's desk ceremony describes comparing by eye. See
/// [`Store::trust_candidate`]'s doc comment for why this is derived rather
/// than accepted as a caller-supplied argument.
///
/// Truncating to four bytes (32 bits) is what the proposal's own ceremony UX
/// calls for, not a strength this function chose; a deliberate search for a
/// second key colliding with a specific already-pinned fingerprint is well
/// within reach of ordinary hardware at this width. That is a property of
/// the ceremony's display format, inherited here rather than introduced —
/// named here rather than silently widened, since changing the width is a
/// product decision about what the operator compares
/// at the desk, not a decision this store gets to make alone.
fn fingerprint_of(public_key: &str) -> String {
    let digest = Sha256::digest(public_key.as_bytes());
    hex::encode(&digest[..4])
}

/// Refuses `key_text` if it does not decode as a well-formed, non-weak
/// ed25519 public key. Called only from [`Store::promote_candidate`] — see
/// that method's doc comment for why this one call is a deliberate exception
/// to this module's otherwise-strict "do not parse key material" rule.
/// Anything that is not even a well-formed curve point is refused here too
/// (not just weak ones): a key nothing can ever verify a real signature
/// against is exactly as useless to pin as a weak one, and refusing it here
/// is a better failure than pinning it and refusing every subsequent
/// verification attempt against it forever after.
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

/// Refuses anything that is not a safe single path component: non-empty and
/// every character ASCII alphanumeric, `-` or `_` — covering plain hex, a
/// UUID's hyphenated form, and any key fingerprint spelled in either.
/// Deliberately excludes `.`, so no allowed string can ever spell `.` or
/// `..`. Every value this module turns into a filename — a `request_id`, a
/// signer `fingerprint` — goes through this first, even though both are
/// meant to be minted by trusted code elsewhere (a random hex id, a key
/// fingerprint) rather than typed in by a device. Trusting that blindly here
/// is exactly the shape of bug `crates/tunel-cp/src/browse.rs`'s doc comment
/// warns about: the one interpreter that turns a caller-supplied string into
/// a path is where containment is enforced, regardless of how trustworthy the
/// caller is assumed to be upstream.
fn require_safe_component(s: &str) -> anyhow::Result<()> {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Ok(());
    }
    anyhow::bail!("not a safe path component: {s:?}")
}

/// Moves `src` to `dest`, preferring an atomic rename and falling back to a
/// copy-then-remove when the two are not on the same filesystem (`EXDEV`) —
/// the store's own root and a caller's scratch/temp directory are not
/// guaranteed to share one. The fallback still fsyncs the destination before
/// removing the source, so a crash between the two never leaves neither copy
/// intact. Either path fsyncs the affected directories afterward — see
/// [`fsync_parent_dir`] — so the move itself, not just the bytes, survives a
/// crash.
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
    // A found-and-fixed defect: the fallback used to run these same steps
    // inline, and any failure partway — the read, the write, either fsync,
    // the final unlink of `src` — returned an error while whatever had
    // already landed at `dest` stayed there. `staged/`'s own occupancy
    // check ([`Store::any_pending_meta_exists`]) only ever looks at `.meta`
    // files, so an orphaned `.bundle` left this way is invisible to it and
    // was never swept by anything — it simply accumulated. In this crate's
    // real deployment `/tmp` (where a stager's scratch file lives) is
    // tmpfs and the store root is not, so this `EXDEV` branch is the normal
    // path here, not a rare one; a full disk or a stager disconnecting
    // mid-upload took it on every affected call. `copy_across_devices` is
    // now the only thing that can fail here, and any error it returns is
    // met with an unconditional best-effort removal of `dest` before this
    // function's own `?` propagates the error — so no path through
    // `record_stage` (the only production caller that can reach a genuine
    // `EXDEV`) can return `Err` while leaving a partial bundle behind.
    // [`Store::sweep_orphaned_bundles`] is the second, independent line of
    // defense for the case nothing here can catch at all: a hard kill or a
    // power loss between two of `copy_across_devices`'s own steps, where no
    // Rust code ever runs to clean up after itself.
    if let Err(e) = copy_across_devices(src, dest) {
        let _ = fs::remove_file(dest);
        return Err(e);
    }
    Ok(())
}

/// The actual byte-moving half of [`place_file`]'s cross-filesystem
/// fallback, factored out so [`place_file`] can wrap *every* failure mode
/// of this function — not just the ones a caller happened to anticipate —
/// in one cleanup site rather than several.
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

/// Replaces `path`'s contents with `text`, atomically and owner-only — the
/// same shape `crates/tunel-cp/src/lockfile.rs::write_replacing` uses, kept
/// as its own small copy here rather than a cross-crate dependency: this
/// crate is root-owned and deliberately does not depend on `tunel-cp`, which
/// runs as the operator. Unlike that copy, this one also fsyncs the
/// destination's parent directory after the rename — a `fsync` on the temp
/// file only guarantees the file's own bytes; the directory entry the rename
/// creates or repoints needs its own fsync to be durable across a crash, and
/// this is where `serial` and every staged `.meta` file are written.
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

/// fsyncs the directory containing `path`. A `fsync` on a file guarantees
/// only that file's own data and metadata; the directory entry a rename or a
/// new file's creation adds (or repoints) needs its own fsync for the
/// *operation itself* — not just the bytes — to be durable across a crash.
/// Without this, `serial` can revert to an earlier value after power loss
/// even though the write that advanced it called `sync_all` on the file, and
/// a `consume_pending` move can appear to have never happened despite the
/// moved file's own data being safely on disk.
fn fsync_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Sets `path`'s mode to `0700` — owner-only, including the execute bit for
/// traversal — for a **directory** this store itself creates. Never call
/// this on a file: see [`set_file_private`].
fn set_dir_private(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o700)) {
        // Not escalated to `Err`: every caller of this function already
        // creates `path` itself moments before calling this (`Store::
        // prepare_layout`), so a failure here is a real anomaly, not an
        // ordinary condition worth aborting startup over -- but it must not
        // be silent either. This directory can hold pinned signer keys
        // (`signers/`) or candidates awaiting the desk's own comparison
        // (`candidates/`); a mode that stayed wider than intended is exactly
        // the class of defect `narrow_socket_group` (`main.rs`) already logs
        // loudly for the same reason.
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "could not set this directory to 0700; it may be more permissive than intended"
        );
    }
    Ok(())
}

/// Sets `path`'s mode to `0600` — owner-only, no execute bit — for a
/// **file**. `place_file`'s rename path used to call the directory-mode
/// setter on its destination, which left a freshly staged `.bundle` — bytes
/// nobody has verified yet — with the execute bit set. A `.bundle`'s content
/// is never meant to run; nothing in this crate should hand a caller a path
/// with `0700` on it that isn't a directory.
fn set_file_private(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Held for as long as the lock is: `flock` is released when the last
/// descriptor for the open file description is closed, which is what
/// dropping this does. The same shape as `crates/tunel-cp/src/lockfile.rs::
/// FileLock`, kept local for the reason [`write_atomic`]'s doc comment
/// gives.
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

    /// Like [`Self::acquire`], but never blocks: `Ok(None)` means another
    /// holder already has the lock, distinguished from every other failure
    /// mode, which is still `Err`. Exists for [`Store::try_open`] — see that
    /// method's own doc comment for why a caller needs this distinction
    /// rather than the plain blocking wait every other opener wants.
    fn try_acquire(path: &Path) -> anyhow::Result<Option<Self>> {
        let file = Self::open_lock_file(path)?;
        // SAFETY: same as `acquire` — `LOCK_NB` only changes whether the
        // call blocks, not what memory it touches.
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

// -------------------------------------------------- in-module unit tests
//
// `Store::retain` is a private helper (see its own doc comment for why, and
// the note on `Store::consume_pending`) — an integration test under
// `tests/` only sees `pub` items, so its own coverage has to live
// here, as a submodule of the module that can actually see it.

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

    /// Property: the root lines are ordinary log lines: they append and read
    /// back with an empty `sha256` and the request in `detail`.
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
    // the original — both assertions failed. Reverted afterward.

    #[test]
    fn retain_alone_does_not_free_the_pending_slot() {
        // The property that made `retain_installed` unsafe as a *public*
        // method, pinned here against the private helper directly: calling
        // `retain` on a bundle that is still `staged/`'s pending one moves
        // the bytes into `installed/` but does not touch the `.meta` — on
        // its own, this reproduces the exact window the old public
        // `retain_installed` opened. `consume_pending` is what
        // fixes this (it calls `retain` and then removes the `.meta` in the
        // same call); this test exists to show `retain` alone still has the
        // unsafe shape, which is exactly why it must never be reachable
        // from outside this module on its own.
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

//! Putting a phone-approved bundle's bytes on the system, and taking them
//! back off again.
//!
//! [`plan_install`] turns a [`crate::verify::VerifiedDeploy`] — the record of
//! an operator's tap, already checked against this process's own state — into
//! an ordered [`InstallPlan`]: a description of exactly what installing it
//! would do, built entirely from metadata (which targets the approved bundle
//! named, and how large each is) without ever touching a filesystem.
//! [`execute_install`] then either reports that description
//! ([`RunMode::DryRun`]) or carries it out ([`RunMode::Live`]).
//!
//! **Nothing here calls [`crate::store::Store::consume_pending`].** That call
//! is what moves the approved bundle's bytes out of `staged/` and into
//! `installed/<serial>.bundle` in the same step that frees the one-shot
//! approval slot. A caller must invoke `consume_pending` and hand the
//! resulting [`crate::store::RetainedBundle`] to [`InstallTargets::new`] —
//! nothing else in this crate can produce one. See that type's own doc
//! comment for why this is enforced as a type a caller cannot fabricate,
//! not merely a documented convention: an earlier version of this module
//! carried a bare `PathBuf` here, which is reproducibly exploitable —
//! installing straight from `staged/` without ever calling
//! `consume_pending` at all —
//! the exact replay window `consume_pending`'s own `compile_fail` doctest
//! already closed once, at the method level, rebuilt one type up because
//! nothing stopped this module from holding a path to the wrong directory.
//!
//! ## Live mode holds the caller's own `Store` — it does not open a second one
//!
//! [`RunMode::Live`] carries a `&Store` rather than a path to open one from.
//! A caller reaching this module has already called `verify_deploy`,
//! `next_serial` and `consume_pending` — all of which need a `Store` open —
//! so it already holds one. An earlier version of [`execute_install`] opened
//! its *own* `Store` internally to append the install record, which
//! deadlocks: [`crate::store::Store::open`] takes a blocking, whole-directory
//! `flock`, and a second file description in the *same process* blocks
//! forever waiting for the first (still held by the caller) to release.
//! Reproduced against the real shape a caller has: the process hung
//! indefinitely with both binaries already switched over, `pwa/` updated,
//! no log entry, neither restart run, and the scratch directory leaked — the
//! exact "new binaries, old daemons" state an automatic-rollback watchdog
//! would need to catch, reached with no crash and no
//! attacker, on the ordinary happy path. Taking the already-open `Store` as
//! a parameter removes the second `flock` acquisition entirely rather than
//! working around it.
//!
//! ## Ordering, and what a crash at each step leaves behind
//!
//! An [`InstallPlan`]'s operations run in a fixed order, and
//! [`execute_install`]'s `Live` path stops at the first one that fails
//! rather than attempting the rest — a partially applied plan must never
//! proceed to the step that makes the machine depend on the partial result,
//! which is what a service restart does. On any failure, the returned
//! [`InstallFailure`] carries the report of every operation *attempted*, not
//! just the underlying error — the operator or the phone-facing
//! `DeployResult` needs to know how far an
//! install actually got, which nothing downstream can reconstruct from a bare
//! error string.
//!
//! 1. **Extract** the quarantined bundle into a fresh scratch directory,
//!    re-validating it with [`crate::bundle::validate_bundle`] and checking
//!    its hash against the expected one first — never trusting a cached
//!    manifest for the bytes an operator's signature actually binds to. A
//!    crash here leaves an orphaned scratch directory and every real target
//!    untouched — safe to retry, and nothing yet depends on the extracted
//!    copy. [`sweep_stale_install_scratch`] is the second, independent line
//!    of defense for the case nothing here can catch at all: a hard kill
//!    between two of this step's own operations, where no Rust code ever
//!    runs to clean up after itself — matching the precedent
//!    `crate::store::Store::sweep_orphaned_bundles` and
//!    `crate::stage::sweep_stale_scratch_files` already set for their own
//!    scratch spaces. Updater startup calls it before binding the service
//!    sockets.
//! 2. **Record intent** (`LogEvent::Installing`) — written before a single
//!    real target is touched, not after. Without this, the only durable
//!    trace of an install was the completion record at step 5, so a crash
//!    between two binaries left a mixed, half-installed set with *zero*
//!    trace in `log.jsonl`, indistinguishable from an approval nobody ever
//!    acted on. A crash here (after the write, before step 3) leaves exactly
//!    that distinguishing mark: an `Installing` line with no matching
//!    completion line for the same serial.
//! 3. **Install each binary**, one at a time, by writing the new bytes to a
//!    randomly named sibling file (never a predictable one — see
//!    [`install_file_atomic`]'s own doc comment for the containment bypass
//!    that closes), `fsync`ing it, and `rename`ing it over the real target.
//!    [`fs::rename`] replaces whatever sits at the destination — a regular
//!    file, or a symlink — without ever following it, which is what makes
//!    this safe even against a destination left as a symlink. A crash here
//!    leaves whichever binaries were already renamed replaced, and the rest
//!    holding their previous contents intact — **exactly the half-installed
//!    set** `crate::watchdog` catches: its `watchdog.json` is already
//!    `installing` by then, and an updater that starts and finds that
//!    restores the copy it took before this step.
//! 4. **Sync `pwa/`**, file by file, the same write-fsync-rename way,
//!    skipping anything named in the preserve set — `vapid-pub.txt` in
//!    particular, which this daemon's install target directory holds but no
//!    bundle ever carries. A bundle carrying a *directory* at a preserved
//!    name is refused outright, by name, rather than failing later with a
//!    bare `EEXIST` naming nothing — see [`sync_pwa_dir`]'s own doc comment.
//! 5. **No completion line here.** `Installed` used to be appended at this
//!    point, before either restart, so a build that died on restart read as
//!    a success. It is now appended by `crate::watchdog` only once a device
//!    has confirmed the new build.
//! 6. **Restart `tunel-cp`.** A *user* unit
//!    ([`restart_tunel_cp`], exactly). A crash here
//!    leaves the old `tunel-cp` running against new binaries elsewhere on
//!    disk — the running process is unaffected until actually restarted.
//! 7. **Restart `tunneld`, last.** `tunneld` is what terminates the phone's
//!    own link, so restarting it is what actually drops that link. Keeping
//!    the two restarts as two distinct [`Operation`]s — never fused — is
//!    what lets `crate::watchdog` run each under its own time limit and roll
//!    back when either fails. Nothing is published between them: the
//!    watchdog publishes `awaiting_commit` only after both have returned,
//!    and a device on the dropped link learns it from the next connection's
//!    replay. This module deliberately does not publish the result itself.
//!
//! ## Rollback
//!
//! A rollback restores the copy `crate::watchdog` took of the live files
//! before the install, using [`install_file_atomic`] and [`replace_pwa_dir`]
//! from this module. There is no retained-bundle rollback any more: the
//! copy of what was live *is* the previous build, whoever installed it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::update::DeployTarget;
use rand::RngCore as _;

use crate::bundle::{self, PREFIX_PWA, PREFIX_TUNEL_CP, PREFIX_TUNEL_RESIDENT, PREFIX_TUNNELD};
use crate::store::{LogEntry, LogEvent, RetainedBundle, Store};
use crate::verify::VerifiedDeploy;

/// Names, inside a bundle's `pwa/` tree, that a sync must never overwrite —
/// generated at install time by this machine, not shipped in any bundle. See
/// `crate::bundle`'s module doc: a bundle carries no config, and a per-server
/// VAPID key is exactly the kind of thing that would otherwise have to be one.
pub const PWA_PRESERVE: &[&str] = &["vapid-pub.txt"];

/// The operator account whose user manager owns `tunel-cp`.
///
/// Validated once, where it enters (`--operator`), so every command built
/// from it names a real-looking account: 1 to 32 bytes of ASCII letters,
/// digits, `.`, `_` and `-`, not starting with `-` (it would read as an
/// option) and never `root` (the control plane does not run as root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator(String);

impl Operator {
    /// Longest account name Linux accepts.
    const MAX_LEN: usize = 32;

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let well_formed = !raw.is_empty()
            && raw.len() <= Self::MAX_LEN
            && !raw.starts_with('-')
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !well_formed || raw == "root" {
            anyhow::bail!(
                "--operator {raw:?} is not a valid account: it must be the non-root account \
                 that runs tunel-cp, 1 to {} characters of letters, digits, '.', '_' or '-', \
                 not starting with '-'",
                Self::MAX_LEN
            );
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `systemctl` against the operator's own user manager, as the updater (root)
/// reaches it.
///
/// `--no-ask-password` on this and every other `systemctl` the updater
/// runs: as root it changes nothing, and run by anyone else from a desktop
/// session (a test that reached the real binary) it fails at once instead
/// of asking polkit, which shows a password dialog on the desktop that can
/// wait there for days.
fn user_manager_command(op: &Operator, tail: &[&str]) -> Vec<String> {
    let mut command: Vec<String> = ["systemctl", "--no-ask-password", "--user", "-M"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    command.push(format!("{}@", op.as_str()));
    command.extend(tail.iter().map(|s| s.to_string()));
    command
}

/// The exact restart command for `tunel-cp`, a user unit in the operator's
/// own systemd manager.
pub(crate) fn restart_tunel_cp(op: &Operator) -> Vec<String> {
    user_manager_command(op, &["restart", "tunel-cp"])
}

/// Asks the operator's user manager something cheap. Any answer at all,
/// exit 0, means it is up.
pub(crate) fn manager_probe(op: &Operator) -> Vec<String> {
    user_manager_command(op, &["show", "--property=Version"])
}

/// `tunneld` is a *system* unit — this daemon runs as root, so a plain
/// `systemctl` reaches it directly.
pub(crate) const RESTART_TUNNELD: &[&str] =
    &["systemctl", "--no-ask-password", "restart", "tunneld"];

/// The default age [`sweep_stale_install_scratch`] requires before it will
/// remove an orphaned scratch extraction directory. Same order as
/// `crate::store::ORPHANED_BUNDLE_STALE_AGE` for the same reason: comfortably
/// longer than any real install could take between creating the directory
/// and finishing with it.
pub const SCRATCH_STALE_AGE: Duration = Duration::from_secs(300);

/// The prefix every scratch extraction directory is named with, in the
/// system temp directory. Shared between [`scratch_extract_dir`] (which
/// appends 128 random bits) and [`sweep_stale_install_scratch`] (which looks
/// for exactly this prefix).
const SCRATCH_DIR_PREFIX: &str = "tunel-updated-install-";

/// Where an install actually writes.
///
/// Deliberately plain, publicly constructible-*ish*: `bin_dir`/`pwa_dir` are
/// public so a test can point them at a temp directory, but
/// `quarantine_bundle` is a [`RetainedBundle`] — a type only
/// `crate::store::Store` can produce — so this struct still cannot be built
/// with a source path this module (or its caller) merely trusts on request.
/// See this module's own doc comment for why that matters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallTargets {
    /// Where the three server binaries are installed. Real value:
    /// `/usr/local/bin`.
    pub bin_dir: PathBuf,
    /// Where the PWA's static assets are installed. Real value:
    /// `/etc/tunel/pwa`.
    pub pwa_dir: PathBuf,
    /// The already-retained bundle to install from. Its own
    /// [`RetainedBundle::serial`] is the ground truth for which serial this
    /// plan installs as — see [`plan_install`]'s doc comment for why that is
    /// preferred over a [`VerifiedDeploy::serial`] that might not agree.
    pub quarantine_bundle: RetainedBundle,
    /// The account whose user manager runs `tunel-cp`.
    pub operator: Operator,
}

impl InstallTargets {
    /// Builds a target set from an already-retained bundle. `bundle` must
    /// come from [`Store::consume_pending`] — the only constructor of
    /// [`RetainedBundle`], so there is no other way to populate this field.
    pub fn new(
        bundle: RetainedBundle,
        bin_dir: PathBuf,
        pwa_dir: PathBuf,
        operator: Operator,
    ) -> Self {
        Self {
            bin_dir,
            pwa_dir,
            quarantine_bundle: bundle,
            operator,
        }
    }
}

/// One step of an [`InstallPlan`], carrying everything [`execute_install`]
/// needs to either describe or perform it — nothing about performing a step
/// is looked up anywhere else at the time it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// Re-validate and extract the quarantined bundle into a fresh scratch
    /// directory. Always the plan's first operation; every other operation
    /// that touches bundle content depends on this one having run first in
    /// the same [`execute_install`] call.
    ExtractBundle {
        from: PathBuf,
        expected_sha256: String,
    },
    /// Install one binary: `source_rel` is its path inside the bundle (e.g.
    /// `bin/tunneld`), `dest` is the real target path (e.g.
    /// `/usr/local/bin/tunneld`).
    InstallBinary {
        source_rel: &'static str,
        dest: PathBuf,
    },
    /// Sync every file under the bundle's `pwa/` tree into `dest`, skipping
    /// anything named in `preserve`.
    SyncPwa {
        dest: PathBuf,
        preserve: Vec<String>,
    },
    /// Append one line to `log.jsonl`. A real plan carries one:
    /// `LogEvent::Installing`, before any binary is touched — see this
    /// module's doc comment on why it matters.
    RecordEvent {
        event: LogEvent,
        request_id: String,
        sha256: String,
        serial: u64,
    },
    /// Restart one systemd unit. `label` is for display; `command` is the
    /// argv actually run.
    RestartUnit {
        label: &'static str,
        command: Vec<String>,
    },
}

impl Operation {
    /// A one-line, human-legible description — what [`RunMode::DryRun`]
    /// reports instead of performing the operation, and what a `Live` run's
    /// own report carries alongside the fact that it actually happened.
    pub fn describe(&self) -> String {
        match self {
            Operation::ExtractBundle {
                from,
                expected_sha256,
            } => format!(
                "extract quarantined bundle {} into a fresh scratch directory, \
                 re-validated against sha256 {expected_sha256}",
                from.display()
            ),
            Operation::InstallBinary { source_rel, dest } => format!(
                "install {source_rel} -> {} (write, fsync, atomic rename)",
                dest.display()
            ),
            Operation::SyncPwa { dest, preserve } => format!(
                "sync pwa/ -> {} (preserving: {})",
                dest.display(),
                preserve.join(", ")
            ),
            Operation::RecordEvent {
                event,
                request_id,
                serial,
                ..
            } => {
                format!("record {event:?} for request {request_id} (serial {serial}) in log.jsonl")
            }
            Operation::RestartUnit { label, command } => {
                format!("restart {label}: {}", command.join(" "))
            }
        }
    }
}

/// An ordered sequence of [`Operation`]s, built by [`plan_install`].
/// `operations` is public rather than hidden behind an iterator:
/// `crate::watchdog` runs the file steps through [`execute_install`] and
/// then each restart itself, under its own time limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub operations: Vec<Operation>,
}

/// Whether [`execute_install`] reports what it would do, or does it.
pub enum RunMode<'a> {
    /// Touches nothing: no file is read, no directory is created, no
    /// process is spawned, no `Store` is touched. Every [`Operation`] is
    /// described from its own fields alone.
    DryRun,
    /// Performs every operation in order, stopping at the first failure.
    /// `store` must be a handle the caller already holds open — never a
    /// fresh [`Store::open`] on the same directory from inside this call —
    /// see this module's doc comment for the deadlock that shape produces.
    /// `restarter` runs each [`Operation::RestartUnit`]; production passes
    /// `crate::watchdog::SystemctlRestarter`, and a test passes one that
    /// records the call and touches no unit. Never a `systemctl` looked up
    /// through a test's `PATH`: a lookup that misses the fake falls through
    /// to the real binary.
    Live {
        store: &'a Store,
        restarter: &'a dyn crate::watchdog::Restarter,
    },
}

/// What [`execute_install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    /// `false` for [`RunMode::DryRun`]; `true` once every operation in the
    /// plan has actually run.
    pub performed: bool,
    /// One line per [`Operation`], in order — see [`Operation::describe`].
    pub report: Vec<String>,
}

/// Returned by [`execute_install`] when a `Live` run fails partway through.
/// Carries both the underlying cause and the report of every operation
/// *attempted* before it — a caller (an operator deciding whether to roll
/// back, or the phone-facing `DeployResult`) needs
/// to know how far the install actually got, which a bare error string
/// cannot say.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct InstallFailure {
    #[source]
    pub error: anyhow::Error,
    pub report: Vec<String>,
}

/// Builds the plan for installing `v`. Reads no filesystem, opens no store:
/// every operation is derived from `v`'s own metadata
/// ([`VerifiedDeploy::targets`], `bundle_sha256`, `request_id`) and
/// `targets`'s configured paths.
///
/// **The plan's serial comes from `targets.quarantine_bundle.serial()`, not
/// `v.serial`.** [`VerifiedDeploy::serial`]'s own doc comment states that it
/// is a *peek*, taken before a serial was actually minted, and that nothing
/// guarantees a later mint returns the same number. `targets.
/// quarantine_bundle` can only have been produced by
/// [`Store::consume_pending`], which returns the serial it was *actually*
/// called with — the ground truth for what got installed. Preferring it
/// here means a caller that (incorrectly) mints one serial and consumes
/// under it, but still passes the stale `v` through for its `request_id`/
/// `bundle_sha256`, still gets a plan and a log record keyed to the serial
/// that is actually true on disk, not the one `v` happened to claim earlier.
///
/// Unrecognised target names (anything [`crate::bundle::validate_bundle`]
/// could not itself have produced) are silently skipped rather than
/// installed — this can only happen if `v` was hand-built rather than
/// produced by [`crate::verify::verify_deploy`]. The updater's own binary is
/// not one of the four names `crate::bundle::ALLOWED_PREFIXES` recognises at
/// all, which is what keeps it outside every plan this function can ever
/// build.
pub fn plan_install(v: &VerifiedDeploy, targets: &InstallTargets) -> InstallPlan {
    build_plan(
        targets,
        v.request_id.clone(),
        v.bundle_sha256.clone(),
        targets.quarantine_bundle.serial(),
        &v.targets,
    )
}

/// The plan [`plan_install`] returns, built from plain values.
fn build_plan(
    targets: &InstallTargets,
    request_id: String,
    bundle_sha256: String,
    serial: u64,
    target_list: &[DeployTarget],
) -> InstallPlan {
    let mut operations = vec![
        Operation::ExtractBundle {
            from: targets.quarantine_bundle.path().to_path_buf(),
            expected_sha256: bundle_sha256.clone(),
        },
        Operation::RecordEvent {
            event: LogEvent::Installing,
            request_id,
            sha256: bundle_sha256,
            serial,
        },
    ];

    let mut carries_pwa = false;
    for target in target_list {
        if let Some((source_rel, dest_name)) = binary_mapping(&target.name) {
            operations.push(Operation::InstallBinary {
                source_rel,
                dest: targets.bin_dir.join(dest_name),
            });
        } else if target.name == PREFIX_PWA {
            carries_pwa = true;
        }
        // Anything else is not a name `validate_bundle` can produce; see
        // `plan_install`'s own doc comment.
    }
    if carries_pwa {
        operations.push(Operation::SyncPwa {
            dest: targets.pwa_dir.clone(),
            preserve: PWA_PRESERVE.iter().map(|s| s.to_string()).collect(),
        });
    }

    operations.push(Operation::RestartUnit {
        label: "tunel-cp",
        command: restart_tunel_cp(&targets.operator),
    });
    operations.push(Operation::RestartUnit {
        label: "tunneld",
        command: RESTART_TUNNELD.iter().map(|s| s.to_string()).collect(),
    });

    InstallPlan { operations }
}

/// Which `(source path inside the bundle, filename under `bin_dir`)` a
/// bundle target name maps to, or `None` for anything that is not one of the
/// three server binaries (`pwa/`, or anything unrecognised).
fn binary_mapping(bundle_target_name: &str) -> Option<(&'static str, &'static str)> {
    if bundle_target_name == PREFIX_TUNNELD {
        Some((PREFIX_TUNNELD, "tunneld"))
    } else if bundle_target_name == PREFIX_TUNEL_CP {
        Some((PREFIX_TUNEL_CP, "tunel-cp"))
    } else if bundle_target_name == PREFIX_TUNEL_RESIDENT {
        Some((PREFIX_TUNEL_RESIDENT, "tunel-resident"))
    } else {
        None
    }
}

/// Runs `plan` under `mode`. See the module doc for the full ordering and
/// crash-safety account of what `Live` performs, and for why `Live` carries
/// its own `&Store` rather than opening one.
pub fn execute_install(
    plan: &InstallPlan,
    mode: RunMode,
) -> Result<InstallOutcome, InstallFailure> {
    let mut report = Vec::with_capacity(plan.operations.len());

    let (store, restarter) = match mode {
        RunMode::DryRun => {
            for op in &plan.operations {
                report.push(op.describe());
            }
            return Ok(InstallOutcome {
                performed: false,
                report,
            });
        }
        RunMode::Live { store, restarter } => (store, restarter),
    };

    let mut extracted: Option<PathBuf> = None;
    let result = (|| -> anyhow::Result<()> {
        for op in &plan.operations {
            report.push(op.describe());
            match op {
                Operation::ExtractBundle {
                    from,
                    expected_sha256,
                } => {
                    let dir = scratch_extract_dir()?;
                    extract_bundle(from, expected_sha256, &dir).inspect_err(|_| {
                        let _ = fs::remove_dir_all(&dir);
                    })?;
                    extracted = Some(dir);
                }
                Operation::InstallBinary { source_rel, dest } => {
                    let dir = extracted
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("install ordered before extraction"))?;
                    install_file_atomic(&dir.join(source_rel), dest, 0o755)?;
                }
                Operation::SyncPwa { dest, preserve } => {
                    let dir = extracted
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("pwa sync ordered before extraction"))?;
                    sync_pwa_dir(&dir.join("pwa"), dest, preserve)?;
                }
                Operation::RecordEvent {
                    event,
                    request_id,
                    sha256,
                    serial,
                } => {
                    store.append_log(LogEntry {
                        ts: proto::frame::now_ms(),
                        event: *event,
                        request_id: request_id.clone(),
                        sha256: sha256.clone(),
                        serial: Some(*serial),
                        sig: None,
                        detail: None,
                    })?;
                }
                Operation::RestartUnit { label, command } => {
                    restarter.restart(label, command, crate::watchdog::RESTART_TIME_LIMIT)?
                }
            }
        }
        Ok(())
    })();

    if let Some(dir) = &extracted {
        let _ = fs::remove_dir_all(dir);
    }

    match result {
        Ok(()) => Ok(InstallOutcome {
            performed: true,
            report,
        }),
        Err(error) => Err(InstallFailure { error, report }),
    }
}

// ------------------------------------------------------------- extraction

/// A path in the system temp directory, named from 128 bits of its own
/// randomness so two concurrent installs never collide on it. `create_dir`
/// (never `create_dir_all` on the leaf itself) is what makes the random name
/// load-bearing rather than decorative: creating the directory fails outright
/// if anything — including a symlink an attacker managed to pre-place at
/// this exact name — already sits there.
fn scratch_extract_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let dir = std::env::temp_dir().join(format!("{SCRATCH_DIR_PREFIX}{}", hex::encode(raw)));
    // `mode(0o700)` — owner-only — matters independently of the random
    // name: `std::env::temp_dir()` (`/tmp` in production) is world-listable,
    // and a `fs::create_dir` with no mode is created at `0777 & !umask`,
    // which under a permissive umask leaves the bytes about to be renamed
    // into `/usr/local/bin` world-readable (and the directory itself
    // world-writable) for the whole extract-to-install span, not a
    // microsecond window. `DirBuilder::create` (non-recursive, the default)
    // still fails outright if anything already sits at this exact path —
    // the same load-bearing property `fs::create_dir` gave, kept here.
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| {
            anyhow::anyhow!(
                "could not create scratch extraction dir {}: {e}",
                dir.display()
            )
        })?;
    Ok(dir)
}

/// Removes any `tunel-updated-install-*` scratch extraction directory older
/// than `stale_after` from the system temp directory — the second,
/// independent line of defense for a directory a hard kill orphaned mid
/// install, where no Rust code ever ran to clean up after itself. Matches
/// `crate::store::Store::sweep_orphaned_bundles` and
/// `crate::stage::sweep_stale_scratch_files`'s own precedent, including
/// their posture: best-effort (a directory that cannot be listed, or one
/// entry that cannot be inspected or removed, is skipped rather than failing
/// the whole sweep), and returns how many were actually removed.
///
/// Called during updater startup before its service sockets are bound.
pub fn sweep_stale_install_scratch(stale_after: Duration) -> usize {
    let dir = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(SCRATCH_DIR_PREFIX) {
            continue;
        }
        let path = entry.path();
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
        match fs::remove_dir_all(&path) {
            Ok(()) => {
                removed += 1;
                tracing::info!(
                    path = %path.display(),
                    "install: removed an orphaned scratch extraction directory"
                );
            }
            Err(err) => tracing::warn!(
                path = %path.display(),
                error = %err,
                "install: could not remove an orphaned scratch extraction directory"
            ),
        }
    }
    removed
}

/// Re-validates `from` against `expected_sha256` and extracts every target
/// entry into `dest_dir`, preserving the bundle's own relative layout
/// (`bin/tunneld`, `pwa/app.js`, ...) so later operations can find a given
/// target at the same relative path [`crate::bundle::ALLOWED_PREFIXES`]
/// names it at.
///
/// Two passes over the same immutable file: the first is
/// [`bundle::validate_bundle`] itself, run again from scratch — never a
/// cached [`crate::bundle::BundleManifest`] — so the hash this function
/// checks is one this process computed over the exact bytes it is about to
/// extract, not a claim carried alongside them. The second walks the same
/// tar stream again to actually place bytes on disk. Nothing else can have
/// written to `from` between the two passes: it is `installed/<serial>.
/// bundle`, moved there once by [`Store::consume_pending`], root-owned and
/// `0600`, and never touched again by anything in this crate.
fn extract_bundle(from: &Path, expected_sha256: &str, dest_dir: &Path) -> anyhow::Result<()> {
    let file = File::open(from)
        .map_err(|e| anyhow::anyhow!("opening quarantined bundle {}: {e}", from.display()))?;
    let manifest = bundle::validate_bundle(file).map_err(|e| {
        anyhow::anyhow!(
            "quarantined bundle at {} failed re-validation: {e}",
            from.display()
        )
    })?;
    if manifest.sha256() != expected_sha256 {
        anyhow::bail!(
            "quarantined bundle at {} hashes to {}, not the {expected_sha256} the operator \
             approved; refusing to install",
            from.display(),
            manifest.sha256()
        );
    }

    let file = File::open(from)
        .map_err(|e| anyhow::anyhow!("re-opening quarantined bundle {}: {e}", from.display()))?;
    let mut archive = tar::Archive::new(file);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type() != tar::EntryType::Regular {
            // Nothing but a regular file survives `validate_bundle`; anything
            // else here would mean the file changed since the first pass,
            // which the following relative-path check also cannot excuse.
            continue;
        }
        let raw_path = entry.path()?.into_owned();
        let Some(rel) = extraction_relpath(&raw_path)? else {
            continue; // meta.json: carries no installable content
        };
        let dest = dest_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            // Owner-only, matching `scratch_extract_dir`'s own reasoning:
            // this directory sits under `std::env::temp_dir()` (world-
            // listable in production) and everything under it is the exact
            // bytes about to be renamed into `/usr/local/bin`/`/etc/tunel/
            // pwa` for the whole extract-to-install span.
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        // Owner-only at creation (`mode(0o600)`), not a bare `fs::write` —
        // that call is `0666 & !umask`, which under a permissive umask
        // leaves an extracted binary world-readable before it is ever
        // installed. `create(true).truncate(true)` matches `fs::write`'s
        // own semantics (create if absent, replace if present); every
        // filename under `dest_dir` is derived from `extraction_relpath`'s
        // own containment check, never from anything this loop trusts on
        // its own.
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&dest)?;
        out.write_all(&buf)?;
    }
    Ok(())
}

/// The extraction-relative path for a validated bundle entry's own tar path,
/// or `None` for `meta.json` (the one entry `validate_bundle` allows that is
/// not itself something to install). A second, independent path-safety check
/// on the extraction pass — even though the first pass already proved every
/// entry's path is safe over these exact immutable bytes — because
/// extraction is where a path actually reaches the filesystem, and this
/// module does not trust its own first pass blindly to guard that. Mirrors
/// `crate::bundle`'s own component-walk check on the same kind of path,
/// against a private function this module cannot call directly.
fn extraction_relpath(raw: &Path) -> anyhow::Result<Option<PathBuf>> {
    let mut components = raw.components();
    let first = components.next();
    if first.map(|c| c.as_os_str()) == Some(std::ffi::OsStr::new("meta.json"))
        && components.next().is_none()
    {
        return Ok(None);
    }
    for c in raw.components() {
        if !matches!(c, std::path::Component::Normal(_)) {
            anyhow::bail!(
                "bundle entry escapes its own path during extraction: {}",
                raw.display()
            );
        }
    }
    Ok(Some(raw.to_path_buf()))
}

// ------------------------------------------------------------- installing

/// Writes `bytes` (read from `src`) to `dest` by way of a randomly named
/// sibling temp file: write, `fsync` the file, `rename` over `dest`, `fsync`
/// the parent directory. [`fs::rename`] replaces whatever sits at `dest` — a
/// regular file, or a symlink — without ever following it, which is the
/// property that makes this safe to call even when `dest` is a symlink: the
/// link itself is replaced, and whatever it pointed at is never opened, let
/// alone written through.
///
/// **The sibling's name is 128 random bits, opened with `create_new`
/// (`O_CREAT | O_EXCL`), never a predictable one.** An earlier version named
/// it deterministically from `dest`'s own filename and this process's pid,
/// opened with plain `create`/`truncate` — pre-placing a symlink at that
/// exact, guessable path is reproducible against that version: this
/// process's write landed as
/// root in a file *outside* the intended target directory entirely, and the
/// final `rename` then moved the *symlink* itself onto `dest`, so the system
/// went on to execute whatever sat at the attacker's path, silently, with
/// every later install writing through the same symlink again.
/// `create_new` refuses outright — never follows — anything already sitting
/// at the chosen path, per POSIX `O_EXCL`'s own guarantee for a path that
/// names a symlink; combined with 128 bits of randomness, nothing can be
/// pre-placed at a path this call will ever choose. This also closes a
/// second, independent defect the same deterministic name produced: pid
/// reuse could make a *stale regular file* left over from a previous crash
/// reappear at the exact sibling path, and this call would open it without
/// `truncate` failing loudly — `mode()` only applies at *creation*, so an
/// old, wrongly permissioned leftover silently produced a non-executable
/// binary that installed "successfully" and then failed to `exec` at the
/// next restart. A fresh, randomly named file every time has no leftover to
/// collide with.
///
/// On any failure the partially written temp file is removed rather than
/// left behind; `dest` itself is never opened for writing directly, so a
/// failure here — a full disk, a permissions problem, anything short of the
/// final `rename` itself failing — always leaves `dest` exactly as it was
/// before this call, never truncated or partially overwritten.
pub(crate) fn install_file_atomic(src: &Path, dest: &Path, mode: u32) -> anyhow::Result<()> {
    let bytes = fs::read(src)
        .map_err(|e| anyhow::anyhow!("reading extracted file {}: {e}", src.display()))?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| anyhow::anyhow!("creating {}: {e}", parent.display()))?;
    }
    let tmp = sibling_scratch_path(dest);

    let write = (|| -> anyhow::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        // `.mode()` above is a *creation* mode, and the kernel masks it with
        // the process umask -- this daemon's unit sets `UMask=0077`
        // deliberately (it is what keeps the store and the sockets tight), so
        // a binary asked for at `0o755` is created `0700` and a file asked
        // for at `0o644` is created `0600`. Nothing then executes or reads
        // them: `tunneld` runs as its own account and `tunel-cp` as the
        // operator, and both die at exec with `203/EXEC`. Set the mode
        // explicitly so it is exactly what the caller asked for whatever the
        // ambient umask is. Through the open fd rather than the path, so no
        // other name for this file can be chmodded instead; before both the
        // fsync (so the mode is durable with the data) and the rename (so the
        // destination never appears at a mode it was not meant to have).
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write {
        let _ = fs::remove_file(&tmp);
        return Err(anyhow::anyhow!("writing {}: {e}", tmp.display()));
    }

    fs::rename(&tmp, dest).map_err(|e| anyhow::anyhow!("installing {}: {e}", dest.display()))?;
    fsync_parent_dir(dest);
    Ok(())
}

/// A randomly named sibling of `dest`, for [`install_file_atomic`]'s
/// write-then-rename. See that function's own doc comment for why the name
/// must be unpredictable rather than derived from `dest` and a pid.
fn sibling_scratch_path(dest: &Path) -> PathBuf {
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("install");
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    dest.with_file_name(format!(".{file_name}.installing-{}", hex::encode(raw)))
}

/// Creates `dir` (and any missing parents), then forces `mode` on it -- but
/// only when this call is what created it.
///
/// `create_dir_all` applies `0o777 & !umask`, and this daemon runs under
/// `UMask=0077`, so a directory it creates is owner-only. Nothing but root
/// can then traverse it, and `tunneld` -- which serves the PWA as its own
/// account -- gets `EACCES` on every asset inside. Same masking that bit
/// [`install_file_atomic`]; a fix there alone would leave a bundle shipping
/// its first `pwa/` subdirectory silently unreadable.
///
/// An **existing** directory is left exactly as it is: its mode is the
/// operator's to choose, and a sync is not the place to overwrite that.
fn create_dir_traversable(dir: &Path, mode: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
        .map_err(|e| anyhow::anyhow!("setting the mode on {}: {e}", dir.display()))?;
    Ok(())
}

/// Copies every regular file under `src` into `dest`, mirroring the
/// directory structure and skipping anything named in `preserve`. Never
/// deletes a file in `dest` that `src` does not contain — that is what an
/// install wants (a bundle's `pwa/` is laid over the live one).
/// [`replace_pwa_dir`] is the operation that also deletes, for a restore.
///
/// **A bundle carrying a *directory* at a preserved name is refused
/// outright, by name.** `crate::bundle::validate_bundle` allows any regular
/// file under `pwa/`, so nothing stops a bundle from shipping a directory
/// where this daemon's own provisioning put a real file (`vapid-pub.txt` in
/// particular). Without this check, `fs::create_dir_all` on a destination
/// that already exists as a file failed with a bare `EEXIST` naming no path
/// at all — refusing explicitly here, before that call, says what collided
/// and why. Every other filesystem error from this function is wrapped with
/// the path it names, for the same reason.
pub(crate) fn sync_pwa_dir(src: &Path, dest: &Path, preserve: &[String]) -> anyhow::Result<()> {
    create_dir_traversable(dest, 0o755)?;
    let entries =
        fs::read_dir(src).map_err(|e| anyhow::anyhow!("reading {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| anyhow::anyhow!("reading {}: {e}", src.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|e| anyhow::anyhow!("inspecting {}: {e}", entry.path().display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_string();
        let dest_path = dest.join(&name);
        let is_preserved = preserve.iter().any(|p| p.as_str() == name_str);
        if file_type.is_dir() {
            if is_preserved {
                anyhow::bail!(
                    "bundle's pwa/ tree carries a directory at {}, a name this daemon \
                     preserves as a file; refusing rather than guessing which is right",
                    entry.path().display()
                );
            }
            sync_pwa_dir(&entry.path(), &dest_path, preserve)?;
        } else if file_type.is_file() {
            if is_preserved {
                continue;
            }
            install_file_atomic(&entry.path(), &dest_path, 0o644)?;
        }
    }
    Ok(())
}

/// Makes `dest` hold exactly what `src` holds: every regular file under
/// `src` is written into `dest`, and every entry of `dest` that `src` does
/// not have — a file the failed build introduced, say — is removed. Names
/// in `preserve` are left exactly as they are on disk, at any depth, in
/// both directions: never overwritten, never removed.
///
/// This is the restore half of the watchdog, and it differs from
/// [`sync_pwa_dir`] on purpose. An install lays a bundle's `pwa/` over the
/// live directory and never deletes, but a restore must not let anything
/// the failed build added survive into the build it puts back.
///
/// `dest` itself is kept, not swapped for a new directory: its mode is the
/// operator's to choose (see [`create_dir_traversable`]), and the updater's
/// unit can write only inside it, not beside it. Entries whose type differs
/// from `src`'s (a directory where `src` has a file) are removed before the
/// copy, so the copy never has to rename a file over a directory.
pub(crate) fn replace_pwa_dir(src: &Path, dest: &Path, preserve: &[String]) -> anyhow::Result<()> {
    if dest.is_dir() {
        prune_absent(Some(src), dest, preserve)?;
    }
    sync_pwa_dir(src, dest, preserve)
}

/// Removes from `dest` every entry that `src` lacks or holds as a different
/// type, recursing into directories both hold. `src: None` means "src has
/// nothing here": everything but a preserved name goes, and the directory
/// itself is left for the caller to remove once it is empty.
fn prune_absent(src: Option<&Path>, dest: &Path, preserve: &[String]) -> anyhow::Result<()> {
    let entries =
        fs::read_dir(dest).map_err(|e| anyhow::anyhow!("reading {}: {e}", dest.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| anyhow::anyhow!("reading {}: {e}", dest.display()))?;
        let name = entry.file_name();
        if preserve
            .iter()
            .any(|p| p.as_str() == name.to_string_lossy())
        {
            continue;
        }
        let dest_path = entry.path();
        let dest_meta = fs::symlink_metadata(&dest_path)
            .map_err(|e| anyhow::anyhow!("inspecting {}: {e}", dest_path.display()))?;
        let src_path = src.map(|s| s.join(&name));
        let src_meta = src_path.as_ref().and_then(|p| fs::symlink_metadata(p).ok());
        if dest_meta.is_dir() {
            let both_dirs = src_meta.as_ref().is_some_and(|m| m.is_dir());
            prune_absent(
                if both_dirs { src_path.as_deref() } else { None },
                &dest_path,
                preserve,
            )?;
            if !both_dirs {
                remove_dir_if_empty(&dest_path)?;
            }
        } else {
            let both_files = dest_meta.is_file() && src_meta.as_ref().is_some_and(|m| m.is_file());
            if !both_files {
                fs::remove_file(&dest_path)
                    .map_err(|e| anyhow::anyhow!("removing {}: {e}", dest_path.display()))?;
            }
        }
    }
    fsync_parent_dir(&dest.join("."));
    Ok(())
}

/// Removes `dir` unless something preserved is still inside it.
fn remove_dir_if_empty(dir: &Path) -> anyhow::Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ENOTEMPTY) => Ok(()),
        Err(e) => Err(anyhow::anyhow!("removing {}: {e}", dir.display())),
    }
}

/// fsyncs the directory containing `path`, best-effort. A `fsync` on a file
/// guarantees only that file's own data; the directory entry a rename
/// repoints needs its own fsync for the rename *itself* to be durable across
/// a crash. Best-effort (errors ignored) because a caller that cannot fsync
/// its own parent directory has a worse problem than this function can
/// usefully report on partway through an install already committed to
/// proceeding.
fn fsync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

// --------------------------------------------------------------- tests
//
// `scratch_extract_dir` and `extract_bundle` are private, so their own
// coverage of the mode they leave files at has to live here, as a submodule
// of the module that can actually see them (`tests/install.rs` can only
// reach `pub` items).

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest as _, Sha256};
    use std::sync::Mutex;

    /// Serializes any test in this module that manipulates the *process*
    /// umask — umask is not a per-thread attribute, and `cargo test` runs
    /// test functions from one binary on separate threads by default, so
    /// two concurrent save-set-restore sequences could otherwise interleave
    /// and leave the ambient umask corrupted for whichever test observes it
    /// last.
    static UMASK_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn alice() -> Operator {
        Operator::parse("alice").unwrap()
    }

    /// Property: both restart commands are exactly these vectors, each
    /// carries `--no-ask-password`, and the `tunel-cp` one names the
    /// configured operator's manager, in the plan as well as on its own.
    /// Without `--no-ask-password` a `systemctl` run by anyone but root from
    /// a desktop session asks polkit, which shows a password dialog on the
    /// desktop; with it the call fails at once instead.
    ///
    /// Mutation: hard-code another account in `restart_tunel_cp`, or drop
    /// `--no-ask-password` from either command. Run: an `assert_eq!` fails.
    #[test]
    fn the_tunel_cp_restart_names_the_configured_operator() {
        assert_eq!(
            restart_tunel_cp(&alice()),
            [
                "systemctl",
                "--no-ask-password",
                "--user",
                "-M",
                "alice@",
                "restart",
                "tunel-cp"
            ]
        );
        assert_eq!(
            RESTART_TUNNELD,
            &["systemctl", "--no-ask-password", "restart", "tunneld"]
        );
    }

    /// Property: the probe is exactly this vector for the configured
    /// operator and carries `--no-ask-password`.
    #[test]
    fn the_manager_probe_names_the_configured_operator() {
        assert_eq!(
            manager_probe(&alice()),
            [
                "systemctl",
                "--no-ask-password",
                "--user",
                "-M",
                "alice@",
                "show",
                "--property=Version"
            ]
        );
    }

    /// Property: ordinary and unusual-but-legal account names parse; names
    /// that are empty, root, contain whitespace, a slash or an `@`, start
    /// with `-`, or are longer than 32 bytes are refused with a message
    /// that names `--operator`.
    #[test]
    fn operator_names() {
        for good in ["alice", "jo.doe", "ci_runner-2"] {
            assert_eq!(Operator::parse(good).unwrap().as_str(), good);
        }
        let long = "a".repeat(33);
        for bad in ["", "root", "a b", "a/b", "a@b", "-x", long.as_str()] {
            let err = Operator::parse(bad).unwrap_err().to_string();
            assert!(err.contains("--operator"), "{bad:?}: {err}");
            assert!(!err.contains("  "), "{bad:?}: a run of spaces in {err:?}");
        }
        assert_eq!(
            Operator::parse("root").unwrap_err().to_string(),
            "--operator \"root\" is not a valid account: it must be the non-root account \
             that runs tunel-cp, 1 to 32 characters of letters, digits, '.', '_' or '-', \
             not starting with '-'"
        );
        assert!(Operator::parse(&"a".repeat(32)).is_ok());
    }

    /// Property: the scratch extraction directory is owner-only (`0700`)
    /// regardless of the process's ambient umask — this directory sits
    /// under `std::env::temp_dir()` (world-listable in production) and
    /// holds the exact bytes about to be renamed into `/usr/local/bin`.
    ///
    /// Mutation: remove the `.mode(0o700)` call from `scratch_extract_dir`,
    /// reverting to a bare `fs::create_dir`. Run: under this test's `umask
    /// 0000`, the directory is created at `0777` instead, and the
    /// `assert_eq!` fails.
    #[test]
    fn scratch_extract_dir_is_owner_only_even_under_a_permissive_umask() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `umask` takes and returns a plain integer; no memory is
        // touched. Held under `UMASK_TEST_LOCK` for the whole window.
        let previous = unsafe { libc::umask(0o000) };
        let result = scratch_extract_dir();
        unsafe {
            libc::umask(previous);
        }
        let dir = result.expect("scratch_extract_dir should succeed");
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            mode, 0o700,
            "the scratch extraction directory must be owner-only even under umask 0000"
        );
    }

    /// Property: a file `extract_bundle` writes is owner-only (`0600`)
    /// regardless of the process's ambient umask — same reasoning as above,
    /// for the files themselves rather than the directory holding them.
    ///
    /// Mutation: replace the `OpenOptions::new().mode(0o600)...` write with
    /// a bare `fs::write(&dest, &buf)`. Run: under this test's `umask
    /// 0000`, the extracted file is created at `0666` instead, and the
    /// `assert_eq!` fails.
    #[test]
    fn extract_bundle_writes_files_owner_only_even_under_a_permissive_umask() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut builder = tar::Builder::new(Vec::new());
        let content = b"hello-tunneld";
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "bin/tunneld", &content[..])
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let sha256 = hex::encode(Sha256::digest(&bytes));

        let scratch = tempfile::tempdir().unwrap();
        let bundle_path = scratch.path().join("bundle.tar");
        std::fs::write(&bundle_path, &bytes).unwrap();
        let dest_dir = tempfile::tempdir().unwrap();

        // SAFETY: see the sibling test above.
        let previous = unsafe { libc::umask(0o000) };
        let result = extract_bundle(&bundle_path, &sha256, dest_dir.path());
        unsafe {
            libc::umask(previous);
        }
        result.expect("extract_bundle should succeed");

        use std::os::unix::fs::PermissionsExt as _;
        let extracted = dest_dir.path().join("bin/tunneld");
        let mode = std::fs::metadata(&extracted).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "an extracted file must be owner-only even under umask 0000"
        );
    }

    /// Property: an installed file carries **exactly** the mode the caller
    /// asked for, even under a restrictive umask -- which is production, not
    /// a corner case: `deploy/tunel-updated.service` sets `UMask=0077` on
    /// purpose, and a creation mode is masked by it.
    ///
    /// The two sibling tests above both pin *narrowing* under `umask 0000`.
    /// Neither can see this, because `0000` is precisely the umask under
    /// which a creation mode is applied unmasked -- so both passed while
    /// every binary a real deploy installed landed at `0700 root:root`,
    /// `tunneld` (its own account) and `tunel-cp` (the operator's) crash-
    /// looped on `203/EXEC`, and the tunnel stayed down until the modes were
    /// repaired by hand. Widening under a restrictive umask is a different
    /// property from narrowing under a permissive one, and needs its own test.
    ///
    /// Mutation: remove the `f.set_permissions(...)` call from
    /// `install_file_atomic`. Run: the installed file is `0700`, not `0755`,
    /// and the `assert_eq!` fails.
    #[test]
    fn install_file_atomic_applies_its_mode_under_a_restrictive_umask() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let scratch = tempfile::tempdir().unwrap();
        let src = scratch.path().join("tunneld");
        std::fs::write(&src, b"payload").unwrap();
        let dest = scratch.path().join("installed").join("tunneld");

        // SAFETY: `umask` takes and returns a plain integer; no memory is
        // touched. Held under `UMASK_TEST_LOCK` for the whole window. `0o077`
        // is the unit's own value, so this reproduces production exactly.
        let previous = unsafe { libc::umask(0o077) };
        let result = install_file_atomic(&src, &dest, 0o755);
        unsafe {
            libc::umask(previous);
        }
        result.expect("install_file_atomic should succeed");

        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o755,
            "an installed binary must be executable by the accounts that run it, \
             whatever the ambient umask is"
        );
    }

    /// Property: a directory `sync_pwa_dir` creates is traversable by the
    /// account that serves the assets inside it, under the same restrictive
    /// umask. `tunneld` reads `pwa/` as its own user, so an owner-only
    /// directory is `EACCES` on every file beneath it.
    ///
    /// Mutation: replace `create_dir_traversable(dest, 0o755)` with a bare
    /// `fs::create_dir_all(dest)`. Run: the nested directory is `0700` and
    /// the `assert_eq!` fails.
    #[test]
    fn sync_pwa_dir_creates_traversable_directories_under_a_restrictive_umask() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let scratch = tempfile::tempdir().unwrap();
        let src = scratch.path().join("pwa");
        std::fs::create_dir_all(src.join("assets")).unwrap();
        std::fs::write(src.join("assets").join("app.js"), b"console.log(1)").unwrap();
        let dest = scratch.path().join("served");

        // SAFETY: see the sibling test above.
        let previous = unsafe { libc::umask(0o077) };
        let result = sync_pwa_dir(&src, &dest, &[]);
        unsafe {
            libc::umask(previous);
        }
        result.expect("sync_pwa_dir should succeed");

        use std::os::unix::fs::PermissionsExt as _;
        let dir_mode = std::fs::metadata(dest.join("assets"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            dir_mode, 0o755,
            "a directory holding served assets must be traversable by the serving account"
        );

        let file_mode = std::fs::metadata(dest.join("assets").join("app.js"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            file_mode, 0o644,
            "a served asset must be readable by the serving account"
        );
    }
}

//! Writing a phone-approved bundle's files onto the system, and restoring the
//! previous files.
//!
//! [`plan_install`] turns a [`crate::verify::VerifiedDeploy`] (an operator's
//! approval, already checked against this process's own state) into an
//! ordered [`InstallPlan`]. The plan lists exactly what the install does and
//! is built from metadata alone (the targets the approved bundle names),
//! without touching a filesystem. [`execute_install`] either reports the plan
//! ([`RunMode::DryRun`]) or carries it out ([`RunMode::Live`]).
//!
//! **Nothing here calls [`crate::store::Store::consume_pending`].** That call
//! moves the approved bundle from `staged/` to `installed/<serial>.bundle` in
//! the same step that frees the single approval slot. The caller must call
//! `consume_pending` and pass the resulting [`crate::store::RetainedBundle`]
//! to [`InstallTargets::new`]. Nothing else in this crate can construct a
//! `RetainedBundle`. With a plain `PathBuf` in its place, a caller could
//! install straight from `staged/` without calling `consume_pending`, which
//! reopens the replay window that `consume_pending`'s `compile_fail` doctest
//! closes at the method level. That type's doc comment has the details.
//!
//! ## Live mode uses the caller's `Store` and never opens a second one
//!
//! [`RunMode::Live`] carries a `&Store`, not a path to open one from. A caller
//! reaching this module has already called `verify_deploy`, `next_serial` and
//! `consume_pending`, which all need an open `Store`. Opening a second
//! `Store` here would deadlock: [`crate::store::Store::open`] takes a
//! blocking `flock` on the store directory, and a second open file
//! description in the same process waits for the first, which the caller
//! still holds. When an install opened its own `Store` to append its record,
//! the process hung with both binaries already replaced, `pwa/` updated, no
//! log entry, neither restart run, and the scratch directory left behind:
//! new binaries under old daemons, on an ordinary install with no crash and
//! no attacker.
//!
//! ## Ordering, and what a crash at each step leaves behind
//!
//! An [`InstallPlan`]'s operations run in a fixed order. [`execute_install`]'s
//! `Live` path stops at the first failure, so a partially applied plan never
//! reaches a service restart, the step that makes the machine depend on the
//! result. On failure, the returned [`InstallFailure`] carries the report of
//! every operation attempted as well as the error, because the operator and
//! the phone's `DeployResult` need to know how far the install got, which a
//! bare error string does not say.
//!
//! 1. **Extract** the quarantined bundle into a new scratch directory. The
//!    bundle is validated again with [`crate::bundle::validate_bundle`] and
//!    its hash checked against the expected one first, so the bytes the
//!    operator's signature covers are checked directly and no cached manifest
//!    is trusted. A crash here leaves an orphaned scratch directory and every
//!    real target unchanged, so a retry is safe. A hard kill between two of
//!    this step's operations runs no cleanup code, so
//!    [`sweep_stale_install_scratch`] removes such directories later, as
//!    `crate::store::Store::sweep_orphaned_bundles` and
//!    `crate::stage::sweep_stale_scratch_files` do for their scratch.
//!    Updater startup calls it before binding the service sockets.
//! 2. **Record intent** (`LogEvent::Installing`) before any real target is
//!    written. Otherwise a crash between two binaries would leave a mixed set
//!    of binaries with no entry in `log.jsonl`, which reads like an approval
//!    nobody acted on. A crash after this write leaves an `Installing` line
//!    with no completion line for the same serial.
//! 3. **Install each binary**, one at a time: write the new bytes to a
//!    randomly named sibling file (see [`install_file_atomic`] for why the
//!    name must not be predictable), `fsync` it, and `rename` it over the real
//!    target. [`fs::rename`] replaces a regular file or a symlink at the
//!    destination without following it, so a destination left as a symlink
//!    is replaced, not written through. A crash here leaves the binaries
//!    renamed so far replaced and the rest unchanged. `crate::watchdog`
//!    recovers from that mixed set: its `watchdog.json` already says
//!    `installing`, and an updater that starts and finds that state restores
//!    the copy it took before this step.
//! 4. **Sync `pwa/`** file by file with the same write, fsync and rename,
//!    skipping every name in the preserve set, in particular `vapid-pub.txt`,
//!    which the install target directory holds and no bundle carries. A
//!    bundle with a directory at a preserved name is refused with that name,
//!    instead of failing later with a bare `EEXIST` (see [`sync_pwa_dir`]).
//! 5. **No completion line is written here.** `crate::watchdog` appends
//!    `Installed` only after a device confirms the new build, so a build that
//!    fails on restart is never logged as installed.
//! 6. **Restart `tunel-cp`**, a user unit ([`restart_tunel_cp`]). A crash
//!    here leaves the old `tunel-cp` process running while new binaries sit
//!    on disk. A running process is unaffected until it is restarted.
//! 7. **Restart `tunneld`, last.** `tunneld` carries the phone's link, so
//!    restarting it drops that link. The two restarts are separate
//!    [`Operation`]s so that `crate::watchdog` can run each under its own time
//!    limit and roll back when either fails. Nothing is published between
//!    them. The watchdog publishes `awaiting_commit` after both have
//!    returned, and a device on the dropped link receives it in the next
//!    connection's replay. This module publishes no result.
//!
//! ## Rollback
//!
//! A rollback restores the copy of the live files that `crate::watchdog` took
//! before the install, using this module's [`install_file_atomic`] and
//! [`replace_pwa_dir`]. That copy is the previous build, whichever path
//! installed it, so no retained bundle is needed for a rollback.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::update::DeployTarget;
use rand::RngCore as _;

use crate::bundle::{self, PREFIX_PWA, PREFIX_TUNEL_CP, PREFIX_TUNEL_RESIDENT, PREFIX_TUNNELD};
use crate::store::{LogEntry, LogEvent, RetainedBundle, Store};
use crate::verify::VerifiedDeploy;

/// Names inside a bundle's `pwa/` tree that a sync never overwrites. This
/// machine generates them at install time and no bundle ships them. A bundle
/// carries no configuration (see `crate::bundle`'s module doc), and a
/// per-server VAPID key would otherwise have to be shipped as configuration.
pub const PWA_PRESERVE: &[&str] = &["vapid-pub.txt"];

/// The operator account whose user manager runs `tunel-cp`.
///
/// It is validated once, where it enters (`--operator`), so every command
/// built from it names a plausible account: 1 to 32 bytes of ASCII letters,
/// digits, `.`, `_` and `-`, not starting with `-` (it would parse as an
/// option), and never `root` (the control plane does not run as root).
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

/// A `systemctl` command for the operator's own user manager, run by the
/// updater as root.
///
/// Every `systemctl` the updater runs passes `--no-ask-password`. As root
/// the flag changes nothing. Run by another user from a desktop session (a
/// test that reached the real binary), it makes the call fail at once
/// instead of asking polkit, which would show a password dialog on the
/// desktop that can stay open for days.
fn user_manager_command(op: &Operator, tail: &[&str]) -> Vec<String> {
    let mut command: Vec<String> = ["systemctl", "--no-ask-password", "--user", "-M"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    command.push(format!("{}@", op.as_str()));
    command.extend(tail.iter().map(|s| s.to_string()));
    command
}

/// The restart command for `tunel-cp`, a user unit in the operator's systemd
/// manager.
pub(crate) fn restart_tunel_cp(op: &Operator) -> Vec<String> {
    user_manager_command(op, &["restart", "tunel-cp"])
}

/// A cheap query to the operator's user manager. Exit status 0 means the
/// manager is running.
pub(crate) fn manager_probe(op: &Operator) -> Vec<String> {
    user_manager_command(op, &["show", "--property=Version"])
}

/// `tunneld` is a system unit, and this daemon runs as root, so a plain
/// `systemctl` restarts it.
pub(crate) const RESTART_TUNNELD: &[&str] =
    &["systemctl", "--no-ask-password", "restart", "tunneld"];

/// The default age an orphaned scratch extraction directory must reach before
/// [`sweep_stale_install_scratch`] removes it. It matches
/// `crate::store::ORPHANED_BUNDLE_STALE_AGE`, for the same reason: it is much
/// longer than any real install takes between creating the directory and
/// finishing with it.
pub const SCRATCH_STALE_AGE: Duration = Duration::from_secs(300);

/// The name prefix of every scratch extraction directory in the system temp
/// directory. [`scratch_extract_dir`] appends 128 random bits to it, and
/// [`sweep_stale_install_scratch`] matches it.
const SCRATCH_DIR_PREFIX: &str = "tunel-updated-install-";

/// Where an install writes.
///
/// `bin_dir` and `pwa_dir` are public so a test can point them at a
/// temporary directory. `quarantine_bundle` is a [`RetainedBundle`], which
/// only `crate::store::Store` can produce, so the struct cannot be built with
/// an arbitrary source path (see this module's doc comment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallTargets {
    /// Where the three server binaries are installed. Production value:
    /// `/usr/local/bin`.
    pub bin_dir: PathBuf,
    /// Where the PWA's static assets are installed. Production value:
    /// `/etc/tunel/pwa`.
    pub pwa_dir: PathBuf,
    /// The retained bundle to install from. Its [`RetainedBundle::serial`]
    /// decides which serial the plan installs as (see [`plan_install`] for why
    /// it takes precedence over [`VerifiedDeploy::serial`]).
    pub quarantine_bundle: RetainedBundle,
    /// The account whose user manager runs `tunel-cp`.
    pub operator: Operator,
}

impl InstallTargets {
    /// Builds a target set from a retained bundle. [`Store::consume_pending`] is
    /// the only constructor of [`RetainedBundle`], so `bundle` always comes from
    /// it.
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

/// One step of an [`InstallPlan`]. Each variant carries everything
/// [`execute_install`] needs to describe or perform it, so nothing is looked
/// up elsewhere when the step runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// Validate the quarantined bundle again and extract it into a new scratch
    /// directory. Always the plan's first operation. Every other operation
    /// that reads bundle content depends on it having run earlier in the same
    /// [`execute_install`] call.
    ExtractBundle {
        from: PathBuf,
        expected_sha256: String,
    },
    /// Install one binary. `source_rel` is its path inside the bundle (for
    /// example `bin/tunneld`), and `dest` is the real target path (for example
    /// `/usr/local/bin/tunneld`).
    InstallBinary {
        source_rel: &'static str,
        dest: PathBuf,
    },
    /// Sync every file under the bundle's `pwa/` tree into `dest`, skipping
    /// every name in `preserve`.
    SyncPwa {
        dest: PathBuf,
        preserve: Vec<String>,
    },
    /// Append one line to `log.jsonl`. A real plan carries one,
    /// `LogEvent::Installing`, before any binary is written (module doc,
    /// "Ordering", step 2).
    RecordEvent {
        event: LogEvent,
        request_id: String,
        sha256: String,
        serial: u64,
    },
    /// Restart one systemd unit. `label` is for display, and `command` is the
    /// argv that runs.
    RestartUnit {
        label: &'static str,
        command: Vec<String>,
    },
}

impl Operation {
    /// A one-line description. [`RunMode::DryRun`] reports it instead of
    /// performing the operation, and a `Live` run reports it for each operation
    /// it performs.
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
/// `operations` is public because `crate::watchdog` runs the file steps
/// through [`execute_install`] and then runs each restart itself, under its
/// own time limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub operations: Vec<Operation>,
}

/// Whether [`execute_install`] reports what it would do, or does it.
pub enum RunMode<'a> {
    /// Changes nothing: no file is read, no directory created, no process
    /// started, no `Store` used. Each [`Operation`] is described from its own
    /// fields.
    DryRun,
    /// Performs every operation in order and stops at the first failure.
    /// `store` must be the handle the caller already holds, never a new
    /// [`Store::open`] on the same directory from inside this call (module doc,
    /// "Live mode uses the caller's `Store`", describes the deadlock).
    /// `restarter` runs each [`Operation::RestartUnit`]. Production passes
    /// `crate::watchdog::SystemctlRestarter`, and a test passes one that
    /// records the call and restarts no unit. A test never relies on a fake
    /// `systemctl` found through `PATH`, because a lookup that misses the fake
    /// runs the real binary.
    Live {
        store: &'a Store,
        restarter: &'a dyn crate::watchdog::Restarter,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    /// `false` for [`RunMode::DryRun`], `true` once every operation in the plan
    /// has run.
    pub performed: bool,
    /// One line per [`Operation`], in order (see [`Operation::describe`]).
    pub report: Vec<String>,
}

/// The error [`execute_install`] returns when a `Live` run fails partway.
/// It carries the cause and the report of every operation attempted before
/// it, because the operator deciding on a rollback, and the phone's
/// `DeployResult`, need to know how far the install got.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct InstallFailure {
    #[source]
    pub error: anyhow::Error,
    pub report: Vec<String>,
}

/// Builds the plan for installing `v`. Reads no filesystem and opens no
/// store: every operation comes from `v`'s metadata
/// ([`VerifiedDeploy::targets`], `bundle_sha256`, `request_id`) and the paths
/// in `targets`.
///
/// **The plan's serial is `targets.quarantine_bundle.serial()`, not
/// `v.serial`.** [`VerifiedDeploy::serial`] is a peek taken before a serial
/// was minted, and a later mint is not guaranteed to return the same number.
/// `targets.quarantine_bundle` can only come from [`Store::consume_pending`],
/// which records the serial it was called with, the serial actually
/// installed. So a caller that mints one serial and consumes under it, while
/// passing a stale `v` for its `request_id` and `bundle_sha256`, still gets a
/// plan and a log record under the serial on disk.
///
/// Target names that [`crate::bundle::validate_bundle`] cannot produce are
/// skipped without error. That happens only if `v` was built by hand rather
/// than by [`crate::verify::verify_deploy`]. The updater's own binary is not
/// one of the four names in `crate::bundle::ALLOWED_PREFIXES`, so no plan
/// this function builds can include it.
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
        // Any other name is one `validate_bundle` cannot produce (see
        // `plan_install`'s doc comment).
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

/// The `(path inside the bundle, filename under bin_dir)` pair for a bundle
/// target name, or `None` for a name that is not one of the three server
/// binaries (`pwa/`, or an unknown name).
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

/// Runs `plan` under `mode`. The module doc describes the order of the `Live`
/// steps, what a crash at each leaves, and why `Live` carries the caller's
/// `&Store`.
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

/// Creates a scratch directory in the system temp directory, named with 128
/// random bits so two concurrent installs never share it. `DirBuilder::create`
/// is not recursive, so it fails if anything already exists at that name,
/// including a symlink an attacker placed there.
fn scratch_extract_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let dir = std::env::temp_dir().join(format!("{SCRATCH_DIR_PREFIX}{}", hex::encode(raw)));
    // `mode(0o700)` matters separately from the random name.
    // `std::env::temp_dir()` (`/tmp` in production) is world-listable, and a
    // directory created with no mode gets `0777 & !umask`. Under a permissive
    // umask that leaves the bytes about to be renamed into `/usr/local/bin`
    // world-readable, and the directory world-writable, for the whole time
    // from extraction to install.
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

/// Removes every `tunel-updated-install-*` scratch extraction directory older
/// than `stale_after` from the system temp directory. A hard kill during an
/// install leaves such a directory behind with no cleanup code run. Like
/// `crate::store::Store::sweep_orphaned_bundles` and
/// `crate::stage::sweep_stale_scratch_files`, it is best-effort: a directory
/// that cannot be listed, or an entry that cannot be inspected or removed, is
/// skipped. Returns how many directories were removed.
///
/// Called during updater startup, before the service sockets are bound.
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

/// Validates `from` against `expected_sha256` again and extracts every target
/// entry into `dest_dir` at its relative path in the bundle (`bin/tunneld`,
/// `pwa/app.js`, ...), so later operations find each target at the path
/// [`crate::bundle::ALLOWED_PREFIXES`] gives it.
///
/// The file is read twice. The first pass is a fresh
/// [`bundle::validate_bundle`], not a cached
/// [`crate::bundle::BundleManifest`], so the hash checked is one this process
/// computed over the bytes it is about to extract. The second pass reads the
/// same tar stream again and writes the files. Nothing can write to `from`
/// between the two passes: it is `installed/<serial>.bundle`, moved there
/// once by [`Store::consume_pending`], root-owned, mode `0600`, and never
/// written again by this crate.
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
            // `validate_bundle` accepts only regular files. Any other type here means
            // the file changed after the first pass, and the entry is skipped.
            continue;
        }
        let raw_path = entry.path()?.into_owned();
        let Some(rel) = extraction_relpath(&raw_path)? else {
            continue; // meta.json: carries no installable content
        };
        let dest = dest_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            // Owner-only, for the same reason as in `scratch_extract_dir`: this
            // directory is under `std::env::temp_dir()` (world-listable in
            // production) and holds the bytes about to be renamed into
            // `/usr/local/bin` or `/etc/tunel/pwa` until the install finishes.
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        // Owner-only at creation (`mode(0o600)`). A bare `fs::write` creates
        // `0666 & !umask`, which under a permissive umask leaves an extracted
        // binary world-readable before it is installed.
        // `create(true).truncate(true)` matches `fs::write` (create if absent,
        // replace if present). Every filename under `dest_dir` comes from
        // `extraction_relpath`'s containment check.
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

/// The extraction path for a validated bundle entry's tar path, or `None`
/// for `meta.json`, the one entry `validate_bundle` allows that is not
/// installed. The first pass already checked every path in these bytes. This
/// second check runs where a path reaches the filesystem, so extraction does
/// not depend on the first pass alone. It repeats `crate::bundle`'s
/// component check, which is private to that module.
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

/// Writes the contents of `src` to `dest` through a randomly named sibling
/// temporary file: write, `fsync` the file, `rename` it over `dest`, `fsync`
/// the parent directory. [`fs::rename`] replaces a regular file or a symlink
/// at `dest` without following it, so when `dest` is a symlink the link
/// itself is replaced and its target is never opened or written.
///
/// **The sibling's name is 128 random bits, opened with `create_new`
/// (`O_CREAT | O_EXCL`).** A name derived from `dest`'s filename and the
/// pid, opened with `create` and `truncate`, was exploited in a reproduction:
/// a symlink placed at that predictable path made this process write as root
/// to a file outside the target directory, and the final `rename` moved the
/// symlink onto `dest`, so the system then executed the file at the
/// attacker's path, and every later install wrote through the same symlink.
/// `create_new` fails if anything, a symlink included, already exists at the
/// path (POSIX `O_EXCL`), and with 128 random bits no path this call chooses
/// can be prepared in advance. A predictable name also let pid reuse bring
/// back a regular file left by an earlier crash. Opening that leftover file
/// did not fail, and `mode()` applies only at creation, so a leftover with
/// the wrong mode produced a non-executable binary that installed without error and failed
/// to `exec` at the next restart. A new randomly named file each time cannot
/// collide with a leftover.
///
/// On failure the partly written temporary file is removed. `dest` is never
/// opened for writing, so any failure before the final `rename` (a full
/// disk, a permission error) leaves `dest` exactly as it was.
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
        // `.mode()` above is a creation mode, which the kernel masks with the
        // process umask. This daemon's unit sets `UMask=0077` to keep the store
        // and sockets private, so a binary requested at `0o755` is created
        // `0700` and a file requested at `0o644` is created `0600`. `tunneld`
        // (its own account) and `tunel-cp` (the operator) then cannot execute
        // them and fail with `203/EXEC`. Setting the mode explicitly gives
        // exactly the requested mode under any umask. It is set through the open
        // fd, not the path, so no other name for the file can be changed instead.
        // It is set before the fsync, so the mode is durable with the data, and
        // before the rename, so `dest` never appears with another mode.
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

/// A randomly named sibling of `dest` for [`install_file_atomic`]'s write and
/// rename. That function's doc comment explains why the name must not be
/// derived from `dest` and a pid.
fn sibling_scratch_path(dest: &Path) -> PathBuf {
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("install");
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    dest.with_file_name(format!(".{file_name}.installing-{}", hex::encode(raw)))
}

/// Creates `dir` and any missing parents, then sets `mode` on it, only when
/// this call created it.
///
/// `create_dir_all` applies `0o777 & !umask`, and this daemon runs under
/// `UMask=0077`, so a directory it creates is owner-only. Only root can then
/// traverse it, and `tunneld`, which serves the PWA as its own account, gets
/// `EACCES` on every asset inside. [`install_file_atomic`] has the same
/// masking problem for files. Fixing only that function would leave the
/// first new `pwa/` subdirectory a bundle ships unreadable to `tunneld`.
///
/// An **existing** directory keeps its mode, which the operator chooses.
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

/// Copies every regular file under `src` into `dest`, creating the same
/// directory structure and skipping every name in `preserve`. A file in
/// `dest` that `src` lacks is kept, because an install lays a bundle's
/// `pwa/` over the live one. [`replace_pwa_dir`] also deletes, for a restore.
///
/// **A bundle with a directory at a preserved name is refused, naming the
/// path.** `crate::bundle::validate_bundle` allows any regular file under
/// `pwa/`, so a bundle can ship a directory where provisioning put a real
/// file (`vapid-pub.txt` in particular). Without this check,
/// `fs::create_dir_all` over the existing file fails with a bare `EEXIST`
/// that names no path. Every other filesystem error here is wrapped with its
/// path for the same reason.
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

/// Makes `dest` hold exactly what `src` holds: every regular file under `src`
/// is written into `dest`, and every entry of `dest` that `src` lacks (a file
/// the failed build added, for example) is removed. Names in `preserve` are
/// left as they are on disk at any depth: never overwritten, never removed.
///
/// This is the watchdog's restore, and it differs from [`sync_pwa_dir`] on
/// purpose. An install lays a bundle's `pwa/` over the live directory and
/// deletes nothing, but a restore must remove everything the failed build
/// added.
///
/// `dest` itself is kept, not replaced by a new directory, because its mode
/// is the operator's choice (see [`create_dir_traversable`]) and the
/// updater's unit can write only inside it, not beside it. An entry whose
/// type differs from `src`'s (a directory where `src` has a file) is removed
/// before the copy, so the copy never renames a file over a directory.
pub(crate) fn replace_pwa_dir(src: &Path, dest: &Path, preserve: &[String]) -> anyhow::Result<()> {
    if dest.is_dir() {
        prune_absent(Some(src), dest, preserve)?;
    }
    sync_pwa_dir(src, dest, preserve)
}

/// Removes from `dest` every entry that `src` lacks or holds with a different
/// type, recursing into directories present in both. `src: None` means `src`
/// has nothing at this path: every entry except a preserved name is removed,
/// and the caller removes the directory itself once it is empty.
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

/// Removes `dir` unless a preserved entry is still inside it.
fn remove_dir_if_empty(dir: &Path) -> anyhow::Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ENOTEMPTY) => Ok(()),
        Err(e) => Err(anyhow::anyhow!("removing {}: {e}", dir.display())),
    }
}

/// Fsyncs the directory containing `path`, ignoring errors. An `fsync` on a
/// file makes only that file's data durable. The directory entry a rename
/// changes needs its own fsync for the rename to survive a crash. Errors are
/// ignored because the install has already passed the point where a
/// failure here could be acted on.
fn fsync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

// `scratch_extract_dir` and `extract_bundle` are private, so the tests of
// the modes they create files with are here. `tests/install.rs` can reach
// only `pub` items.

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest as _, Sha256};
    use std::sync::Mutex;

    /// Serializes the tests in this module that change the process umask. The
    /// umask is per process, not per thread, and `cargo test` runs a binary's
    /// tests on separate threads, so two concurrent save, set and restore
    /// sequences could leave the wrong umask for whichever test reads it last.
    static UMASK_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn alice() -> Operator {
        Operator::parse("alice").unwrap()
    }

    /// Property: both restart commands are exactly these vectors, each carries
    /// `--no-ask-password`, and the `tunel-cp` one names the configured
    /// operator's manager. Without `--no-ask-password`, a `systemctl` run by a
    /// user other than root from a desktop session asks polkit, which shows a
    /// password dialog on the desktop. With it, the call fails at once.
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

    /// Property: ordinary and unusual but legal account names parse. Names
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

    /// Property: the scratch extraction directory is owner-only (`0700`) under
    /// any umask. It is under `std::env::temp_dir()` (world-listable in
    /// production) and holds the bytes about to be renamed into
    /// `/usr/local/bin`.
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

    /// Property: a file `extract_bundle` writes is owner-only (`0600`) under any
    /// umask, for the same reason as the directory in the test above.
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

    /// Property: an installed file has exactly the mode the caller requested,
    /// even under a restrictive umask. That is the production case:
    /// `deploy/tunel-updated.service` sets `UMask=0077`, which masks a creation
    /// mode.
    ///
    /// The two tests above check narrowing under `umask 0000`, the umask under
    /// which a creation mode is applied unmasked, so they cannot detect this
    /// failure. Both passed while every binary a real deploy installed was
    /// `0700 root:root`: `tunneld` (its own account) and `tunel-cp` (the
    /// operator's) restarted in a loop on `203/EXEC`, and the tunnel stayed
    /// down until the modes were repaired by hand. Widening under a
    /// restrictive umask is a separate property and needs its own test.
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

        // SAFETY: `umask` takes and returns a plain integer and touches no
        // memory. `UMASK_TEST_LOCK` is held for the whole window. `0o077` is the
        // unit's value, so this reproduces production.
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

    /// Property: a directory `sync_pwa_dir` creates under the same restrictive
    /// umask can be traversed by the account that serves the assets in it.
    /// `tunneld` reads `pwa/` as its own user, so an owner-only directory gives
    /// `EACCES` on every file in it.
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

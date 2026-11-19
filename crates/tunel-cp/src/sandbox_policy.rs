//! What `tunel-cp` hands `tunel-sandbox` for one launch, and the files that
//! launch owns on the host.
//!
//! A unit is started as `tunel-sandbox --policy <file> -- <target argv>`. The
//! sandbox builds the unit's write boundary in a user and mount namespace of
//! its own and then becomes the target, so the target keeps the unit's main
//! pid and cgroup. The policy is rendered by `tunel_sandbox::policy::render`,
//! the same library the sandbox parses it with, so the two cannot disagree on
//! a word.
//!
//! Every launch gets a directory of its own,
//! `<store_dir>/sandbox/<unit>/<launch id>/`, holding the policy and the two
//! directories bound at `/tmp` and `/var/tmp`. A fresh id per launch is what
//! keeps a relaunch from meeting what the previous launch left in its tmp —
//! the MCP relay socket, above all, which a second bind would refuse. The
//! directory lives inside `store_dir`, which every unit hides, so no unit can
//! reach another's tmp from the host side.
//!
//! The directory is removed once its unit is positively gone: by the stop
//! path when the launcher confirms the stop, by the launch itself when the
//! start fails, by a later successful start of the same unit, by forget, and
//! at daemon startup for every unit that is not running. An app's unit name
//! is reused for every app opened on its port, so the same rules are what
//! give each open a tmp of its own.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use tunel_sandbox::policy::{Directive, Ready, INTERFACE_VERSION};

use crate::launcher::LaunchSpec;

/// Where the desk installer puts the sandbox. A unit is never started without
/// it: there is no fallback to systemd's own namespace properties.
pub const DEFAULT_SANDBOX_BIN: &str = "/usr/local/bin/tunel-sandbox";

/// The directory under `store_dir` that holds every launch's own directory.
const SANDBOX_DIR: &str = "sandbox";

/// The refusal steps `tunel-sandbox` names when it cannot create the user and
/// mount namespace at all. On a host that restricts unprivileged user
/// namespaces this is what an unloaded or missing AppArmor profile looks
/// like, so it is reported as the sandbox being unusable rather than as a
/// failed harness.
const NAMESPACE_STEPS: [&str; 4] = ["unshare", "setgroups", "uid_map", "gid_map"];

/// The prefix of every line `tunel-sandbox` writes about itself.
const LINE_PREFIX: &str = "tunel-sandbox: ";

/// The sandbox on this server cannot build a unit's view: it is missing,
/// answers with another interface version, or was refused the namespace it
/// needs. A launch refused for this reason is one the operator fixes at the
/// desk, by running the installer again, so it is told apart from a harness
/// that failed to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxUnavailable {
    pub detail: String,
}

impl std::fmt::Display for SandboxUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the sandbox cannot be used: {}", self.detail)
    }
}

impl std::error::Error for SandboxUnavailable {}

/// The environment variable a debug build reads a file path from: while that
/// file exists, every launch through the development launchers (which run no
/// sandbox) is refused as the sandbox being unavailable. Test-only, like the
/// other `TUNEL_TEST_*` switches: a release build never reads it. It exists so
/// the walkthrough, whose stack runs without systemd, can show what a phone is
/// told on a server whose sandbox is missing. The file is looked for on every
/// launch, so a story can turn the refusal on and off as it goes.
pub const TEST_ONLY_SANDBOX_REFUSAL_ENV: &str = "TUNEL_TEST_ONLY_SANDBOX_REFUSAL";

/// The refusal [`TEST_ONLY_SANDBOX_REFUSAL_ENV`] asks for, if it asks now.
/// Always `Ok` in a release build.
pub fn test_only_refusal(unit: &str) -> Result<(), SandboxUnavailable> {
    #[cfg(debug_assertions)]
    return refusal_named_by(
        std::env::var_os(TEST_ONLY_SANDBOX_REFUSAL_ENV).as_deref(),
        unit,
    );
    #[cfg(not(debug_assertions))]
    {
        let _ = unit;
        Ok(())
    }
}

/// The refusal a switch file at `path` asks for: one while the file exists.
#[cfg(debug_assertions)]
fn refusal_named_by(path: Option<&std::ffi::OsStr>, unit: &str) -> Result<(), SandboxUnavailable> {
    match path {
        Some(path) if Path::new(path).exists() => Err(SandboxUnavailable {
            detail: format!(
                "{unit} was not started: {TEST_ONLY_SANDBOX_REFUSAL_ENV} names a file that exists"
            ),
        }),
        _ => Ok(()),
    }
}

impl SandboxUnavailable {
    /// Whether `err`, or anything beneath it in its chain, is the sandbox
    /// being unavailable.
    pub fn in_chain(err: &anyhow::Error) -> bool {
        err.chain().any(|cause| cause.is::<SandboxUnavailable>())
    }
}

/// The host paths one launch uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxLayout {
    /// `<store_dir>/sandbox/<unit>/<launch id>`.
    pub launch_dir: PathBuf,
    /// The user manager's credential tree, `$XDG_RUNTIME_DIR/credentials`.
    /// Every unit hides it; a unit with a credential of its own gets that one
    /// directory back, read-only.
    pub credentials: PathBuf,
}

impl SandboxLayout {
    pub fn new(store_dir: &Path, unit: &str, launch_id: &str, runtime_dir: &Path) -> Self {
        Self {
            launch_dir: unit_dir(store_dir, unit).join(launch_id),
            credentials: runtime_dir.join("credentials"),
        }
    }

    /// Bound at `/tmp` inside the unit.
    pub fn tmp(&self) -> PathBuf {
        self.launch_dir.join("tmp")
    }

    /// Bound at `/var/tmp` inside the unit.
    pub fn var_tmp(&self) -> PathBuf {
        self.launch_dir.join("var-tmp")
    }

    /// The policy file the sandbox reads, `0600`.
    pub fn policy(&self) -> PathBuf {
        self.launch_dir.join("policy")
    }

    /// Where the user manager puts `unit`'s own credentials.
    pub fn credentials_of(&self, unit: &str) -> PathBuf {
        self.credentials.join(unit)
    }
}

/// A launch id: unique per launch, and a single safe path component.
pub fn new_launch_id() -> String {
    format!(
        "{}-{}",
        proto::frame::now_ms(),
        hex::encode(rand::random::<[u8; 6]>())
    )
}

fn sandbox_root(store_dir: &Path) -> PathBuf {
    store_dir.join(SANDBOX_DIR)
}

/// `<store_dir>/sandbox/<unit>`, holding every launch directory of `unit`.
pub fn unit_dir(store_dir: &Path, unit: &str) -> PathBuf {
    sandbox_root(store_dir).join(unit)
}

fn at_or_under_tmp(path: &Path) -> bool {
    path.starts_with("/tmp") || path.starts_with("/var/tmp")
}

/// A resident's policy, from the same inputs the old systemd properties were
/// built from:
///
/// - `ProtectSystem=strict` with `ProtectHome=read-only` is the sandbox's
///   read-only pass, which every policy gets without a line for it;
/// - each writable root (`ReadWritePaths=`) is `rw`, mandatory, except the
///   state directory of a harness other than the resident's own, which is
///   `rw?` because it exists only where that harness has been installed
///   (unless it is also the project);
/// - each read-only pin (`ReadOnlyPaths=`, every entry optional) is `ro?`;
/// - each control path (`InaccessiblePaths=`, every entry optional) is
///   `hide?`, except one at or under `/tmp` or `/var/tmp`, which the private
///   tmp already covers, and one inside another hidden path, which that path
///   already covers;
/// - `PrivateTmp=yes` is `private-tmp` over this launch's own directories;
/// - `ProtectControlGroups=yes` is `ro-cgroup`;
///
/// plus `ready resident` (the shim sends `READY=1` itself), the hidden
/// credential tree, and, for a launch with an opening prompt, the unit's own
/// credential directory bound back read-only.
pub fn resident_policy(spec: &LaunchSpec, layout: &SandboxLayout) -> Vec<Directive> {
    let mut out = vec![
        Directive::Ready(Ready::Resident),
        Directive::CredentialsHide(layout.credentials.clone()),
    ];
    if spec.prompt.is_some() {
        out.push(Directive::CredentialsOwn(layout.credentials_of(&spec.unit)));
    }
    let others = crate::launcher::other_harness_state_dirs(&spec.home, spec.harness);
    let project = [
        Some(spec.dir.clone()),
        crate::grant::canonical_path(&spec.dir).ok(),
    ];
    for path in crate::launcher::writable_roots(spec) {
        // Another harness's state directory exists only where that harness
        // has run, so it is writable when present and skipped when absent.
        // The project stays mandatory even when it is that directory. A
        // granted root never needs the same exception: a grant of a path
        // that is already writable is already authorized and adds no root.
        let optional = others.contains(&path) && !project.contains(&Some(path.clone()));
        out.push(Directive::Rw { path, optional });
    }
    for path in crate::launcher::authority_readonly_pins(spec) {
        out.push(Directive::Ro {
            path,
            optional: true,
        });
    }
    for path in hidden(&crate::launcher::inaccessible_paths(spec)) {
        out.push(Directive::Hide {
            path,
            optional: true,
        });
    }
    out.push(Directive::PrivateTmp {
        tmp: layout.tmp(),
        var_tmp: layout.var_tmp(),
    });
    out.push(Directive::RoCgroup);
    out
}

/// An app's policy: a resident's confinement, narrowed, from the same inputs
/// the old systemd properties were built from:
///
/// - `ProtectSystem=strict` with `ProtectHome=read-only` is the read-only
///   pass, as for a resident;
/// - each of the manifest's `writes` (`ReadWritePaths=`, every entry
///   optional, so one the app has not created yet never fails the start) is
///   `rw?`, except one at or under `/tmp` or `/var/tmp`, which the private
///   tmp already makes writable;
/// - each control path (`InaccessiblePaths=`, every entry optional) is
///   `hide?`, less those private tmp or another hidden path already covers;
/// - `PrivateTmp=yes` is `private-tmp` over this launch's own directories;
/// - `ProtectControlGroups=yes` is `ro-cgroup`;
///
/// plus `ready app` (a helper the sandbox forks acknowledges the start once
/// the app's own `execve` has happened) and the hidden credential tree. An
/// app never has a credential of its own, so it never gets one back.
pub fn app_policy(l: &crate::app::launch::AppLaunch, layout: &SandboxLayout) -> Vec<Directive> {
    let mut out = vec![
        Directive::Ready(Ready::App),
        Directive::CredentialsHide(layout.credentials.clone()),
    ];
    if let crate::app::manifest::AppKind::Serve { writes, .. } = &l.spec.kind {
        // One at or under `/tmp` or `/var/tmp` is already writable inside the
        // app's own private tmp, and the sandbox refuses a restriction inside
        // a private tmp source, so it is left out, as a hidden path there is.
        for path in writes.iter().filter(|p| !at_or_under_tmp(p)) {
            out.push(Directive::Rw {
                path: path.clone(),
                optional: true,
            });
        }
    }
    for path in hidden(&l.control_paths) {
        out.push(Directive::Hide {
            path,
            optional: true,
        });
    }
    out.push(Directive::PrivateTmp {
        tmp: layout.tmp(),
        var_tmp: layout.var_tmp(),
    });
    out.push(Directive::RoCgroup);
    out
}

/// The control paths as `hide?` lines: those private tmp covers are dropped,
/// and so is any path inside another one in the list, because the outer
/// cover already makes it unreachable and the sandbox refuses a hide nested
/// in a hide.
pub fn hidden(paths: &[PathBuf]) -> Vec<PathBuf> {
    let kept: Vec<&PathBuf> = paths.iter().filter(|p| !at_or_under_tmp(p)).collect();
    let mut out: Vec<PathBuf> = Vec::new();
    for path in &kept {
        let inside_another = kept
            .iter()
            .any(|other| other.as_path() != path.as_path() && path.starts_with(other));
        if !inside_another && !out.contains(path) {
            out.push((*path).clone());
        }
    }
    out
}

/// Refuses a policy the sandbox would refuse, or one it would build wrongly,
/// before anything is started: the library's own rules, and no hidden path
/// above the credential tree (the unit's own credential is bound back by its
/// path, which a cover above it would make unreachable).
pub fn check(directives: &[Directive]) -> anyhow::Result<()> {
    tunel_sandbox::policy::validate(directives)
        .map_err(|e| anyhow::anyhow!("the sandbox policy is not valid: {e}"))?;
    let tree = directives.iter().find_map(|d| match d {
        Directive::CredentialsHide(p) => Some(p),
        _ => None,
    });
    if let Some(tree) = tree {
        for d in directives {
            if let Directive::Hide { path, .. } = d {
                if tree.starts_with(path) {
                    anyhow::bail!(
                        "{} is hidden, and it contains the credential tree {}; nothing at or above that tree may be hidden",
                        path.display(),
                        tree.display()
                    );
                }
            }
        }
    }
    Ok(())
}

/// Asks the sandbox which interface it speaks. `run` executes one argv within
/// a deadline and returns its exit and output, as the launcher's runner does.
pub fn check_interface(
    sandbox_bin: &Path,
    run: impl FnOnce(&[String]) -> anyhow::Result<crate::launcher::Ran>,
) -> Result<(), SandboxUnavailable> {
    let argv = vec![
        sandbox_bin.display().to_string(),
        "--interface-version".to_string(),
    ];
    let unavailable = |detail: String| SandboxUnavailable { detail };
    let ran = run(&argv)
        .map_err(|e| unavailable(format!("{} could not be run: {e:#}", sandbox_bin.display())))?;
    if !ran.ok() {
        return Err(unavailable(format!(
            "{} --interface-version ended {}",
            sandbox_bin.display(),
            ran.describe()
        )));
    }
    let answer = ran.stdout.trim();
    if answer != INTERFACE_VERSION.to_string() {
        return Err(unavailable(format!(
            "{} speaks interface {answer:?} and this control plane speaks {INTERFACE_VERSION}",
            sandbox_bin.display()
        )));
    }
    Ok(())
}

/// Creates the credential tree, `0700`, if the user manager has not yet, so
/// the hide always has something to cover. An existing tree is left as the
/// manager made it.
pub fn ensure_credentials_tree(tree: &Path) -> anyhow::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(tree)
        .map_err(|e| anyhow::anyhow!("creating {}: {e}", tree.display()))
}

/// Creates this launch's directory, which must not exist yet, with its two
/// tmp directories at `1777`, and writes the policy into it at `0600`.
pub fn prepare_launch_dir(layout: &SandboxLayout, directives: &[Directive]) -> anyhow::Result<()> {
    check(directives)?;
    let parent = layout
        .launch_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent", layout.launch_dir.display()))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|e| anyhow::anyhow!("creating {}: {e}", parent.display()))?;
    // Not recursive: a launch directory that already exists is not fresh.
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&layout.launch_dir)
        .map_err(|e| anyhow::anyhow!("creating {}: {e}", layout.launch_dir.display()))?;
    for dir in [layout.tmp(), layout.var_tmp()] {
        std::fs::create_dir(&dir)
            .map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))?;
        // After creation, because the umask applies to `mkdir`'s mode.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o1777))
            .map_err(|e| anyhow::anyhow!("setting the mode of {}: {e}", dir.display()))?;
    }
    let policy = layout.policy();
    let mut fh = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&policy)
        .map_err(|e| anyhow::anyhow!("creating {}: {e}", policy.display()))?;
    fh.write_all(tunel_sandbox::policy::render(directives).as_bytes())?;
    fh.sync_all()?;
    Ok(())
}

/// Removes a directory tree the sandbox's target may have filled with modes
/// that forbid it — a directory left `0500` by a build, say. Every entry is
/// owned by the operator, so making a directory searchable and writable
/// again is always permitted. Symbolic links are removed, never followed.
fn remove_tree(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {}
    }
    open_up(path);
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn open_up(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            open_up(&entry.path());
        }
    }
}

fn warn_removal(path: &Path, result: std::io::Result<()>) {
    if let Err(err) = result {
        tracing::warn!(path = %path.display(), error = %err, "a sandbox launch directory could not be removed");
    }
}

/// Removes one launch's directory. Called only once nothing can be running in
/// it: the unit is gone, or was never started.
pub fn remove_launch_dir(store_dir: &Path, unit: &str, launch_id: &str) {
    let dir = unit_dir(store_dir, unit).join(launch_id);
    warn_removal(&dir, remove_tree(&dir));
    // The unit's own directory goes too once it is empty; a concurrent
    // launch that has just created a sibling keeps it.
    let _ = std::fs::remove_dir(unit_dir(store_dir, unit));
}

/// Removes every launch directory of `unit` but `keep`. Called once the unit
/// is positively gone (`keep` is `None`), or right after a start that the
/// manager confirmed, when the unit's name can belong to no other launch
/// (`keep` is that start's id).
pub fn remove_unit_launch_dirs(store_dir: &Path, unit: &str, keep: Option<&str>) {
    let dir = unit_dir(store_dir, unit);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        if keep.is_some_and(|k| entry.file_name() == k) {
            continue;
        }
        let path = entry.path();
        warn_removal(&path, remove_tree(&path));
    }
    let _ = std::fs::remove_dir(&dir);
}

/// The units that have launch directories, as their directory names say.
pub fn units_with_launch_dirs(store_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(sandbox_root(store_dir)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// Removes the launch directories of every unit `is_gone` says is gone. A
/// reboot or a crashed control plane leaves them behind; a unit whose state
/// cannot be read keeps them.
pub fn sweep_launch_dirs(store_dir: &Path, is_gone: impl Fn(&str) -> bool) {
    for unit in units_with_launch_dirs(store_dir) {
        if is_gone(&unit) {
            remove_unit_launch_dirs(store_dir, &unit, None);
        }
    }
}

/// What a unit's journal says about the sandbox, if anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxJournal {
    /// The sandbox could not create its namespace: the line that says so.
    Namespace(String),
    /// The sandbox refused for another reason (a path, the policy): the line.
    Other(String),
}

/// Reads a unit's journal, one message per line (`journalctl -o cat`), for
/// the sandbox's own refusal. Only a line that starts with the sandbox's
/// prefix is the sandbox's: the unit's target writes to the same journal,
/// and its output quoting the prefix mid-line must never read as the sandbox
/// refusing. A namespace refusal wins over any other line, because it is the
/// one that explains all the rest. An `ignored` line is the sandbox reporting
/// a submount it could not make read-only, not a refusal, and is skipped.
pub fn classify_journal(journal: &str) -> Option<SandboxJournal> {
    let mut other = None;
    for message in journal.lines() {
        let Some(rest) = message.strip_prefix(LINE_PREFIX) else {
            continue;
        };
        let step = rest.split(' ').next().unwrap_or("");
        if step == "ignored" {
            continue;
        }
        if NAMESPACE_STEPS.contains(&step) {
            return Some(SandboxJournal::Namespace(message.to_string()));
        }
        if other.is_none() {
            other = Some(SandboxJournal::Other(message.to_string()));
        }
    }
    other
}

/// What a failed unit's journal says about the sandbox, read through `read`
/// (which runs the query, bounded by the deadline it is handed, and gives its
/// output, or `None` when it could not be read). journald takes a unit's
/// output in on its own schedule, so the read made straight after a refused
/// start can miss the sandbox's line. A first read that finds nothing is
/// therefore made once more, within the same deadline, and never after it.
pub fn read_failed_journal(
    deadline: std::time::Instant,
    mut read: impl FnMut(std::time::Instant) -> Option<String>,
) -> Option<SandboxJournal> {
    if let Some(found) = read(deadline).as_deref().and_then(classify_journal) {
        return Some(found);
    }
    if std::time::Instant::now() >= deadline {
        return None;
    }
    read(deadline).as_deref().and_then(classify_journal)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch is read on every launch: the same launch is refused while
    /// the file is there and allowed once it has gone, so a walkthrough story
    /// can turn it on and off within one running daemon.
    #[test]
    fn the_refusal_switch_follows_its_file_on_every_launch() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/sbx-switch");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(&root).unwrap();
        let switch = dir.path().join("refuse");
        let named = Some(switch.as_os_str());
        assert_eq!(refusal_named_by(named, "resident-m1.service"), Ok(()));
        std::fs::write(&switch, "").unwrap();
        let refused = refusal_named_by(named, "resident-m1.service").unwrap_err();
        assert!(
            refused.detail.contains(TEST_ONLY_SANDBOX_REFUSAL_ENV),
            "{refused}"
        );
        std::fs::remove_file(&switch).unwrap();
        assert_eq!(refusal_named_by(named, "resident-m1.service"), Ok(()));
        assert_eq!(refusal_named_by(None, "resident-m1.service"), Ok(()));
    }
}

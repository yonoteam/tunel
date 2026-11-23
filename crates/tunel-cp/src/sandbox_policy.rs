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
//! Every launch owns a policy and temporary directories under a store-specific
//! 0700 root on host /tmp. The canonical store pathname keys the root; launches
//! never share their temporary directories. A managed tmpfiles exclusion keeps
//! backing alive across control-plane restarts and system cleanup.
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
use std::time::Duration;

use tunel_sandbox::policy::{Directive, Ready, INTERFACE_VERSION};

use crate::launcher::LaunchSpec;

/// Where the desk installer puts the sandbox. A unit is never started without
/// it: there is no fallback to systemd's own namespace properties.
pub const DEFAULT_SANDBOX_BIN: &str = "/usr/local/bin/tunel-sandbox";

/// Legacy backing under `store_dir`, retained only for confirmed-gone cleanup.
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
    /// `<private_root>/<unit>/<launch id>`.
    pub launch_dir: PathBuf,
    /// The user manager's credential tree, `$XDG_RUNTIME_DIR/credentials`.
    /// Every unit hides it; a unit with a credential of its own gets that one
    /// directory back, read-only.
    pub credentials: PathBuf,
}

impl SandboxLayout {
    pub fn new(
        private_root: &Path,
        unit: &str,
        launch_id: &str,
        runtime_dir: &Path,
    ) -> anyhow::Result<Self> {
        component(unit)?;
        component(launch_id)?;
        Ok(Self {
            launch_dir: private_root.join(unit).join(launch_id),
            credentials: runtime_dir.join("credentials"),
        })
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

/// Host backing is keyed by the canonical Unix pathname, not a store alias.
pub fn private_root_in(base: &Path, euid: u32, store_dir: &Path) -> anyhow::Result<PathBuf> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::ffi::OsStrExt as _;
    let canonical = store_dir
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("canonicalizing store {}: {e}", store_dir.display()))?;
    Ok(base.join(format!(
        "tunel-sandbox-{euid}-{}",
        hex::encode(Sha256::digest(canonical.as_os_str().as_bytes()))
    )))
}

fn euid() -> u32 {
    // SAFETY: geteuid has no arguments or failure mode.
    unsafe { libc::geteuid() }
}

fn component(value: &str) -> anyhow::Result<()> {
    let mut parts = Path::new(value).components();
    if value.contains('/')
        || !matches!(parts.next(), Some(std::path::Component::Normal(_)))
        || parts.next().is_some()
    {
        anyhow::bail!("{value:?} must be one nonempty normal path component");
    }
    Ok(())
}

/// Pure metadata predicate, including foreign ownership without a chown fixture.
pub fn private_root_metadata_valid(directory: bool, owner: u32, mode: u32, uid: u32) -> bool {
    directory && owner == uid && mode & 0o7777 == 0o700
}

fn validate_directory(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| anyhow::anyhow!("reading metadata of {}: {e}", path.display()))?;
    if !private_root_metadata_valid(meta.is_dir(), meta.uid(), meta.mode(), euid()) {
        anyhow::bail!(
            "{} must be a real directory owned by {} with mode 0700",
            path.display(),
            euid()
        );
    }
    Ok(())
}

fn create_private_directory(path: &Path) -> anyhow::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(anyhow::anyhow!("creating {}: {error}", path.display()));
        }
    }
    validate_directory(path)
}

/// Path helper for callers sharing a launcher's explicitly injected backing base.
pub fn unit_dir_in(base: &Path, store_dir: &Path, unit: &str) -> anyhow::Result<PathBuf> {
    component(unit)?;
    Ok(private_root_in(base, euid(), store_dir)?.join(unit))
}

/// One query, including draining its pipe, must fit this bound.
pub const PRIVATE_TMP_QUERY_DEADLINE: Duration = Duration::from_secs(5);
pub const PRIVATE_TMP_CONFIG_MAX_BYTES: usize = 1024 * 1024;

/// Query-specific transport seam: fixtures supply an executable, never an env bypass.
#[doc(hidden)]
pub fn read_private_tmp_config_from(executable: &Path) -> anyhow::Result<String> {
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;
    use std::process::{Command, Stdio};
    use std::time::Instant;
    let mut child = Command::new(executable)
        .args(["--cat-config", "--no-pager"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> anyhow::Result<String> {
        let mut pipe = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("tmpfiles query has no stdout"))?;
        let fd = pipe.as_raw_fd();
        // SAFETY: fd belongs to the live stdout pipe; no pointer arguments.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let deadline = Instant::now() + PRIVATE_TMP_QUERY_DEADLINE;
        let mut bytes = Vec::new();
        let mut eof = false;
        loop {
            if Instant::now() >= deadline {
                anyhow::bail!("tmpfiles query timed out");
            }
            let mut buffer = [0u8; 8192];
            if !eof {
                match pipe.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(n) => {
                        if bytes.len() + n > PRIVATE_TMP_CONFIG_MAX_BYTES {
                            anyhow::bail!("tmpfiles configuration exceeds output cap");
                        }
                        bytes.extend_from_slice(&buffer[..n]);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    anyhow::bail!("tmpfiles query ended {status}");
                }
                if eof {
                    return Ok(String::from_utf8(bytes)?);
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_millis().min(20) as i32;
            let mut event = libc::pollfd {
                fd: if eof { -1 } else { fd },
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: event is one initialized pollfd and lives through poll.
            if unsafe { libc::poll(&mut event, 1, millis) } == -1 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

pub fn read_host_private_tmp_config() -> anyhow::Result<String> {
    read_private_tmp_config_from(Path::new("/usr/bin/systemd-tmpfiles"))
}

// Decode only tmpfiles field quoting/C escapes, not glob equivalence or specifiers.
fn rule_fields(line: &str) -> (Vec<(String, bool)>, bool) {
    let mut fields = Vec::new();
    let mut value = Vec::new();
    let mut quoted = None;
    let mut active = false;
    let mut plain = true;
    let mut valid = true;
    let mut bytes = line.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' {
            active = true;
            plain = false;
            let Some(next) = bytes.next() else {
                valid = false;
                break;
            };
            match next {
                b'x' => {
                    let digits: Vec<_> = bytes.by_ref().take(2).collect();
                    let number = std::str::from_utf8(&digits)
                        .ok()
                        .filter(|s| s.len() == 2)
                        .and_then(|s| u8::from_str_radix(s, 16).ok());
                    if let Some(n) = number {
                        value.push(n);
                    } else {
                        valid = false;
                    }
                }
                b'0'..=b'7' => {
                    let mut octal = vec![next];
                    for _ in 0..2 {
                        if bytes.peek().is_some_and(|b| (b'0'..=b'7').contains(b)) {
                            octal.push(bytes.next().unwrap());
                        } else {
                            break;
                        }
                    }
                    match u8::from_str_radix(std::str::from_utf8(&octal).unwrap(), 8) {
                        Ok(n) => value.push(n),
                        Err(_) => valid = false,
                    }
                }
                b'u' | b'U' => {
                    let count = if next == b'u' { 4 } else { 8 };
                    let digits: Vec<_> = bytes.by_ref().take(count).collect();
                    let code = std::str::from_utf8(&digits)
                        .ok()
                        .filter(|s| s.len() == count)
                        .and_then(|s| u32::from_str_radix(s, 16).ok())
                        .and_then(char::from_u32);
                    if let Some(code) = code {
                        let mut encoded = [0u8; 4];
                        value.extend_from_slice(code.encode_utf8(&mut encoded).as_bytes());
                    } else {
                        valid = false;
                    }
                }
                b'n' => value.push(b'\n'),
                b't' => value.push(b'\t'),
                b'r' => value.push(b'\r'),
                b's' => value.push(b' '),
                b'\\' | b'"' | b'\'' | b' ' => value.push(next),
                _ => {
                    valid = false;
                    value.push(next);
                }
            }
        } else if quoted == Some(byte) {
            quoted = None;
        } else if quoted.is_none() && (byte == b'"' || byte == b'\'') {
            active = true;
            plain = false;
            quoted = Some(byte);
        } else if quoted.is_none() && matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
            if active {
                fields.push((String::from_utf8_lossy(&value).into_owned(), plain));
                value.clear();
                active = false;
                plain = true;
            }
        } else {
            active = true;
            value.push(byte);
        }
    }
    if active {
        fields.push((String::from_utf8_lossy(&value).into_owned(), plain));
    }
    (fields, valid && quoted.is_none())
}

pub fn validate_private_tmp_config(text: &str, uid: u32) -> Result<(), SandboxUnavailable> {
    let namespace = format!("/tmp/tunel-sandbox-{uid}-");
    let expected = format!("{namespace}*");
    let mut found = false;
    for line in text
        .lines()
        .map(|line| line.trim_matches(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r')))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (fields, valid) = rule_fields(line);
        let Some((path, plain_path)) = fields.get(1) else {
            continue;
        };
        if !path.starts_with(&namespace) {
            continue;
        }
        if !valid
            || fields[0] != ("x".into(), true)
            || !plain_path
            || path != &expected
            || !(fields.len() == 6 || fields.len() == 7)
            || fields[2..]
                .iter()
                .any(|(word, plain)| word != "-" || !plain)
        {
            return Err(SandboxUnavailable {
                detail: format!("conflicting or uncertain private tmp rule: {line}"),
            });
        }
        found = true;
    }
    if !found {
        return Err(SandboxUnavailable {
            detail: format!("missing managed tmpfiles exclusion: x {expected} - - - -"),
        });
    }
    Ok(())
}

pub fn check_private_tmp_protection(
    read: impl FnOnce() -> anyhow::Result<String>,
) -> Result<(), SandboxUnavailable> {
    let text = read().map_err(|error| SandboxUnavailable {
        detail: format!("reading system tmpfiles configuration: {error:#}"),
    })?;
    validate_private_tmp_config(&text, euid())
}

pub fn check_host_private_tmp_protection() -> Result<(), SandboxUnavailable> {
    check_private_tmp_protection(read_host_private_tmp_config)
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
    let root = parent
        .parent()
        .ok_or_else(|| anyhow::anyhow!("unit directory has no root"))?;
    create_private_directory(root)?;
    create_private_directory(parent)?;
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
pub fn remove_launch_dir_in(base: &Path, store: &Path, unit: &str, launch: &str) {
    let result = (|| -> anyhow::Result<()> {
        component(launch)?;
        let dir = unit_dir_in(base, store, unit)?;
        let root = dir.parent().unwrap();
        if std::fs::symlink_metadata(root).is_err() {
            return Ok(());
        }
        validate_directory(root)?;
        if std::fs::symlink_metadata(&dir).is_err() {
            return Ok(());
        }
        validate_directory(&dir)?;
        let path = dir.join(launch);
        warn_removal(&path, remove_tree(&path));
        let _ = std::fs::remove_dir(dir);
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "sandbox launch cleanup skipped");
    }
}

fn roots(base: &Path, store: &Path) -> anyhow::Result<[PathBuf; 2]> {
    Ok([
        private_root_in(base, euid(), store)?,
        store.canonicalize()?.join(SANDBOX_DIR),
    ])
}

fn clean_unit(root: &Path, unit: &str, keep: Option<&str>) -> anyhow::Result<()> {
    component(unit)?;
    if let Some(keep) = keep {
        component(keep)?;
    }
    if std::fs::symlink_metadata(root).is_err() {
        return Ok(());
    }
    validate_directory(root)?;
    let dir = root.join(unit);
    if std::fs::symlink_metadata(&dir).is_err() {
        return Ok(());
    }
    validate_directory(&dir)?;
    for entry in std::fs::read_dir(&dir)?.flatten() {
        if keep.is_some_and(|keep| entry.file_name() == keep) {
            continue;
        }
        let path = entry.path();
        // remove_tree removes links themselves; it never follows them.
        warn_removal(&path, remove_tree(&path));
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

/// Removes every launch directory of `unit` but `keep`. Called once the unit
/// is positively gone (`keep` is `None`), or right after a start that the
/// manager confirmed, when the unit's name can belong to no other launch
/// (`keep` is that start's id).
pub fn remove_unit_launch_dirs_in(base: &Path, store: &Path, unit: &str, keep: Option<&str>) {
    let result = (|| -> anyhow::Result<()> {
        let [current, legacy] = roots(base, store)?;
        clean_unit(&current, unit, keep)?;
        // A confirmed new start uses current backing, so no legacy directory
        // can belong to it, even if its launch id happens to equal `keep`.
        clean_unit(&legacy, unit, None)
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "sandbox unit cleanup skipped");
    }
}

/// The units with launch directories in the current and legacy roots.
pub fn units_with_launch_dirs_in(base: &Path, store: &Path) -> Vec<String> {
    let result = (|| -> anyhow::Result<Vec<String>> {
        let mut units = std::collections::BTreeSet::new();
        for root in roots(base, store)? {
            if std::fs::symlink_metadata(&root).is_err() {
                continue;
            }
            validate_directory(&root)?;
            for entry in std::fs::read_dir(&root)?.flatten() {
                if validate_directory(&entry.path()).is_ok() {
                    if let Ok(name) = entry.file_name().into_string() {
                        units.insert(name);
                    }
                }
            }
        }
        Ok(units.into_iter().collect())
    })();
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, "sandbox directory enumeration skipped");
        Vec::new()
    })
}

/// Removes launch directories only for units `is_gone` positively confirms gone.
/// Reboots or a crashed control plane can leave them behind; a unit whose state
/// cannot be read keeps them.
pub fn sweep_launch_dirs_in(base: &Path, store: &Path, is_gone: impl Fn(&str) -> bool) {
    for unit in units_with_launch_dirs_in(base, store) {
        if is_gone(&unit) {
            remove_unit_launch_dirs_in(base, store, &unit, None);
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

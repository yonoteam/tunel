//! The policy `tunel-cp` passes to `tunel-sandbox` for one launch, and the
//! host files that launch owns.
//!
//! A unit is started as `tunel-sandbox --policy <file> -- <target argv>`. The
//! sandbox builds the unit's write boundary in a user and mount namespace of
//! its own and then execs the target, so the target keeps the unit's main pid
//! and cgroup. The policy is rendered by `tunel_sandbox::policy::render`, in
//! the same library the sandbox parses it with, so the two cannot interpret a
//! word differently.
//!
//! Every launch owns a policy and temporary directories under a 0700 root on
//! the host's `/tmp`. The root's name is derived from the canonical store
//! pathname, and launches never share temporary directories. A tmpfiles
//! exclusion installed by the desk installer keeps these directories through
//! control-plane restarts and the system's periodic `/tmp` cleaning.
//!
//! A launch directory is removed once its unit is confirmed gone: by the stop
//! path when the launcher confirms the stop, by the launch itself when the
//! start fails, by a later successful start of the same unit, by forget, and
//! at daemon startup for every unit that is not running. An app's unit name
//! is reused for every app opened on its port, so these rules are also what
//! give each app open its own tmp.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tunel_sandbox::policy::{Directive, Ready, INTERFACE_VERSION};

use crate::launcher::LaunchSpec;

/// Where the desk installer puts the sandbox. A unit is never started without
/// it: there is no fallback to systemd's own namespace properties.
pub const DEFAULT_SANDBOX_BIN: &str = "/usr/local/bin/tunel-sandbox";

/// The launch directory location used before the root moved to `/tmp`, kept
/// only so that cleanup of confirmed-gone units also clears it.
const SANDBOX_DIR: &str = "sandbox";

/// The refusal steps `tunel-sandbox` names when it cannot create the user and
/// mount namespace at all. On a host that restricts unprivileged user
/// namespaces, these are the failures a missing or unloaded AppArmor profile
/// produces, so they are reported as the sandbox being unusable rather than
/// as a failed harness.
const NAMESPACE_STEPS: [&str; 4] = ["unshare", "setgroups", "uid_map", "gid_map"];

/// The prefix of every line `tunel-sandbox` writes about itself.
const LINE_PREFIX: &str = "tunel-sandbox: ";

/// The sandbox on this server cannot set up a unit's filesystem view: it is
/// missing, reports another interface version, or was refused the namespace
/// it needs. The operator fixes this at the desk by running the installer
/// again, so the refusal is reported apart from a harness that failed to
/// start.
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

/// The environment variable from which a debug build reads a file path. While
/// that file exists, every launch through the development launchers (which run
/// no sandbox) is refused as the sandbox being unavailable. Like the other
/// `TUNEL_TEST_*` switches it is test-only, and a release build never reads
/// it. It lets the walkthrough, whose stack runs without systemd, show what a
/// phone displays on a server whose sandbox is missing. The file is checked on
/// every launch, so a story can turn the refusal on and off while it runs.
pub const TEST_ONLY_SANDBOX_REFUSAL_ENV: &str = "TUNEL_TEST_ONLY_SANDBOX_REFUSAL";

/// The refusal [`TEST_ONLY_SANDBOX_REFUSAL_ENV`] requests at this moment, if
/// any. Always `Ok` in a release build.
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

/// Refuses while a switch file exists at `path`.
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
    /// Whether `err`, or any cause in its chain, is a `SandboxUnavailable`.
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
    /// Every unit hides it. A unit with a credential of its own has that one
    /// directory bound back, read-only.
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

    /// The host directory bound at `/tmp` inside the unit.
    pub fn tmp(&self) -> PathBuf {
        self.launch_dir.join("tmp")
    }

    /// The host directory bound at `/var/tmp` inside the unit.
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

/// The private root's name is derived from the canonical store pathname, so
/// two spellings of the same store share one root.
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

/// A pure check of the root's metadata, so a test can cover a root owned by
/// another user without a `chown` fixture.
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

/// The unit's directory under `base`, for callers that share a launcher's
/// injected base directory.
pub fn unit_dir_in(base: &Path, store_dir: &Path, unit: &str) -> anyhow::Result<PathBuf> {
    component(unit)?;
    Ok(private_root_in(base, euid(), store_dir)?.join(unit))
}

/// The time limit for one tmpfiles configuration query, including reading
/// all of its output.
pub const PRIVATE_TMP_QUERY_DEADLINE: Duration = Duration::from_secs(5);
pub const PRIVATE_TMP_CONFIG_MAX_BYTES: usize = 1024 * 1024;

/// Runs `executable` as `systemd-tmpfiles`. Test fixtures substitute an
/// executable here, so no environment variable can bypass the query.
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

// Decodes only tmpfiles field quoting and C escapes. It does not evaluate
// glob equivalence or specifiers.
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

/// A resident's policy, built from the same inputs as the systemd properties
/// it replaces:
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
        // that is already writable adds no writable root.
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

/// An app's policy, narrower than a resident's, built from the same inputs as
/// the systemd properties it replaces:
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

/// The control paths to emit as `hide?` lines. Paths that the private tmp
/// covers are dropped, and so is any path inside another one in the list,
/// because the outer hide already makes it unreachable and the sandbox
/// refuses a hide nested in a hide.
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

/// Asks the sandbox for its interface version. `run` executes one argv within
/// a deadline and returns its exit status and output, as the launcher's
/// runner does.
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

/// Creates the credential tree at `0700` if the user manager has not created
/// it yet, so the hide always has a directory to cover. An existing tree is
/// left unchanged.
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

/// Removes a directory tree in which the sandbox's target may have left modes
/// that block removal, such as a directory left `0500` by a build. Every entry
/// is owned by the operator, so making a directory searchable and writable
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

/// Removes every launch directory of `unit` except `keep`. Called once the
/// unit is confirmed gone (`keep` is `None`), or right after a start that the
/// manager confirmed, when the unit's name can belong to no other launch
/// (`keep` is that start's id).
pub fn remove_unit_launch_dirs_in(base: &Path, store: &Path, unit: &str, keep: Option<&str>) {
    let result = (|| -> anyhow::Result<()> {
        let [current, legacy] = roots(base, store)?;
        clean_unit(&current, unit, keep)?;
        // A confirmed new start uses the current root, so no directory in the
        // old location can belong to it, even if its launch id equals `keep`.
        clean_unit(&legacy, unit, None)
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "sandbox unit cleanup skipped");
    }
}

/// The units with launch directories in the current or the old location.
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

/// Removes launch directories only for units that `is_gone` confirms gone. A
/// reboot or a crashed control plane can leave them behind. A unit whose state
/// cannot be read keeps them.
pub fn sweep_launch_dirs_in(base: &Path, store: &Path, is_gone: impl Fn(&str) -> bool) {
    for unit in units_with_launch_dirs_in(base, store) {
        if is_gone(&unit) {
            remove_unit_launch_dirs_in(base, store, &unit, None);
        }
    }
}

/// The sandbox's refusal line found in a unit's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxJournal {
    /// The line reporting that the sandbox could not create its namespace.
    Namespace(String),
    /// The line of a refusal for another reason, such as a path or the
    /// policy.
    Other(String),
}

/// Reads a unit's journal, one message per line (`journalctl -o cat`), for
/// the sandbox's own refusal. Only a line that starts with the sandbox's
/// prefix counts as the sandbox's, because the unit's target writes to the
/// same journal and its output may quote the prefix mid-line. A namespace
/// refusal takes precedence over any other line, because it causes the rest.
/// An `ignored` line reports a submount the sandbox could not make read-only,
/// is not a refusal, and is skipped.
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

/// Classifies a failed unit's journal, read through `read` (which runs the
/// query within the deadline it is given and returns the output, or `None`
/// when it could not be read). journald ingests a unit's output on its own
/// schedule, so a read made immediately after a refused start can miss the
/// sandbox's line. A first read that finds nothing is therefore repeated once,
/// within the same deadline and never after it.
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

// Debug builds only, like the switch itself, because a release build has no
// `refusal_named_by` to test.
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    /// The switch is read on every launch: a launch is refused while the file
    /// exists and allowed once it is removed, so a walkthrough story can turn
    /// it on and off within one running daemon.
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

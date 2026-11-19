//! The policy file `tunel-cp` writes and `tunel-sandbox` reads.
//!
//! ```text
//! tunel-sandbox-policy 1
//! ready resident
//! credentials-hide /run/user/1000/credentials
//! credentials-own /run/user/1000/credentials/resident-x.service
//! rw /home/op/project
//! ro? /home/op/.claude/settings.json
//! hide? /home/op/.local/state/tunel/store
//! private-tmp /home/op/.local/state/tunel/sandbox/u/1/tmp /home/op/.local/state/tunel/sandbox/u/1/var-tmp
//! ro-cgroup
//! ```
//!
//! The first line that is not blank and not a `#` comment is the version
//! line. After it, one directive per line, its words separated by single
//! spaces. Every path is absolute and percent-encoded: each byte outside
//! `A-Z a-z 0-9 / . _ ~ -` is written `%XX` in uppercase hex, and nothing
//! else is escaped. A path therefore never contains a space, a newline or a
//! `#`, so one path can never become a second directive or a comment.
//!
//! Parsing refuses anything [`render`] would not have written: an unknown
//! directive or version, a missing or extra word, a malformed or needless
//! escape, an escaped NUL, a relative or unnormalised path. It also refuses a
//! policy whose meaning would be weaker than it reads: see [`validate`].

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// The version `tunel-sandbox --interface-version` prints, and the version
/// line of every policy it reads. `tunel-cp` refuses to launch through a
/// sandbox that prints anything else.
pub const INTERFACE_VERSION: u32 = 1;

/// The first word of the version line.
pub const HEADER: &str = "tunel-sandbox-policy";

/// How the launch is acknowledged to systemd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    /// `Type=notify`, `NotifyAccess=main`: the target itself (the shim)
    /// sends `READY=1`. The sandbox forks nothing and sends nothing.
    Resident,
    /// `Type=notify`, `NotifyAccess=all`: a helper the sandbox forks before
    /// building the view sends `READY=1` once the target's `execve` has
    /// happened, then `NOTIFYACCESS=none`.
    App,
}

/// One line of a policy. A path marked `optional` is skipped when absent;
/// any other absent path refuses the launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Directive {
    /// Writable (`rw`, `rw?`).
    Rw { path: PathBuf, optional: bool },
    /// Read-only, also inside a writable path (`ro`, `ro?`).
    Ro { path: PathBuf, optional: bool },
    /// Covered by an empty mode-000 inode of its type (`hide`, `hide?`).
    Hide { path: PathBuf, optional: bool },
    /// Host directories (mode 1777) bound at `/tmp` and `/var/tmp`.
    PrivateTmp { tmp: PathBuf, var_tmp: PathBuf },
    /// `/sys/fs/cgroup` read-only.
    RoCgroup,
    /// Which readiness shape the unit uses. Exactly one.
    Ready(Ready),
    /// The user manager's credential tree, covered by an empty directory of
    /// its own. Exactly one; the tree must exist.
    CredentialsHide(PathBuf),
    /// The unit's own credential directory, a direct child of the hidden
    /// tree, bound back read-only inside the cover. At most one.
    CredentialsOwn(PathBuf),
}

/// Why a policy was refused. `line` is 1-based; 0 means the policy as a whole.
/// A path in `reason` is written encoded, so the reason is always one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub line: usize,
    pub reason: String,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line == 0 {
            write!(f, "policy: {}", self.reason)
        } else {
            write!(f, "line {}: {}", self.line, self.reason)
        }
    }
}

impl std::error::Error for PolicyError {}

fn err(line: usize, reason: impl Into<String>) -> PolicyError {
    PolicyError {
        line,
        reason: reason.into(),
    }
}

fn safe(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'~' | b'-')
}

/// A path as one policy word.
pub fn encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if safe(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// One policy word back to a path: only the exact form [`encode_path`]
/// writes, and only an absolute, normalised path.
pub fn decode_path(word: &str) -> Result<PathBuf, String> {
    let b = word.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let (hi, lo) = match (
                    b.get(i + 1).copied().and_then(hex),
                    b.get(i + 2).copied().and_then(hex),
                ) {
                    (Some(h), Some(l)) => (h, l),
                    _ => return Err(format!("malformed escape in {word:?}")),
                };
                let v = hi << 4 | lo;
                if v == 0 {
                    return Err(format!("an escaped NUL in {word:?}"));
                }
                if safe(v) {
                    return Err(format!("a needless escape in {word:?}"));
                }
                out.push(v);
                i += 3;
            }
            c if safe(c) => {
                out.push(c);
                i += 1;
            }
            c => return Err(format!("byte 0x{c:02X} must be escaped in {word:?}")),
        }
    }
    let path = PathBuf::from(OsString::from_vec(out));
    check_normal(&path)?;
    Ok(path)
}

/// Absolute, with no empty, `.` or `..` component and no trailing slash.
fn check_normal(path: &Path) -> Result<(), String> {
    let b = path.as_os_str().as_bytes();
    if b.first() != Some(&b'/') {
        return Err(format!("{} is not absolute", encode_path(path)));
    }
    if b == b"/" {
        return Ok(());
    }
    for c in b[1..].split(|&x| x == b'/') {
        if c.is_empty() || c == b"." || c == b".." {
            return Err(format!("{} is not a normalised path", encode_path(path)));
        }
    }
    Ok(())
}

fn word_of(d: &Directive) -> (&'static str, Vec<&Path>) {
    match d {
        Directive::Rw { path, optional } => (if *optional { "rw?" } else { "rw" }, vec![path]),
        Directive::Ro { path, optional } => (if *optional { "ro?" } else { "ro" }, vec![path]),
        Directive::Hide { path, optional } => {
            (if *optional { "hide?" } else { "hide" }, vec![path])
        }
        Directive::PrivateTmp { tmp, var_tmp } => ("private-tmp", vec![tmp, var_tmp]),
        Directive::RoCgroup => ("ro-cgroup", vec![]),
        Directive::Ready(Ready::Resident) => ("ready resident", vec![]),
        Directive::Ready(Ready::App) => ("ready app", vec![]),
        Directive::CredentialsHide(p) => ("credentials-hide", vec![p]),
        Directive::CredentialsOwn(p) => ("credentials-own", vec![p]),
    }
}

/// The policy text for `directives`, in their order, version line first.
pub fn render(directives: &[Directive]) -> String {
    let mut out = format!("{HEADER} {INTERFACE_VERSION}\n");
    for d in directives {
        let (word, paths) = word_of(d);
        out.push_str(word);
        for p in paths {
            out.push(' ');
            out.push_str(&encode_path(p));
        }
        out.push('\n');
    }
    out
}

/// Reads a policy, refusing anything [`render`] would not write and anything
/// [`validate`] refuses.
pub fn parse(text: &str) -> Result<Vec<Directive>, PolicyError> {
    let mut seen_header = false;
    let mut out: Vec<(usize, Directive)> = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let n = i + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words: Vec<&str> = line.split(' ').collect();
        if words.iter().any(|w| w.is_empty()) {
            return Err(err(n, "words are separated by exactly one space"));
        }
        if !seen_header {
            if words[0] != HEADER || words.len() != 2 {
                return Err(err(
                    n,
                    format!("the first line must be `{HEADER} {INTERFACE_VERSION}`"),
                ));
            }
            if words[1] != INTERFACE_VERSION.to_string() {
                return Err(err(
                    n,
                    format!("policy version {} is not supported (this sandbox reads {INTERFACE_VERSION})", words[1]),
                ));
            }
            seen_header = true;
            continue;
        }
        let args = &words[1..];
        let want = |k: usize| -> Result<(), PolicyError> {
            if args.len() == k {
                Ok(())
            } else {
                Err(err(
                    n,
                    format!("`{}` takes {k} word(s), found {}", words[0], args.len()),
                ))
            }
        };
        let path = |w: &str| decode_path(w).map_err(|e| err(n, e));
        let d = match words[0] {
            kw @ ("rw" | "rw?" | "ro" | "ro?" | "hide" | "hide?") => {
                want(1)?;
                let p = path(args[0])?;
                let optional = kw.ends_with('?');
                match kw.trim_end_matches('?') {
                    "rw" => Directive::Rw { path: p, optional },
                    "ro" => Directive::Ro { path: p, optional },
                    _ => Directive::Hide { path: p, optional },
                }
            }
            "private-tmp" => {
                want(2)?;
                Directive::PrivateTmp {
                    tmp: path(args[0])?,
                    var_tmp: path(args[1])?,
                }
            }
            "ro-cgroup" => {
                want(0)?;
                Directive::RoCgroup
            }
            "ready" => {
                want(1)?;
                match args[0] {
                    "resident" => Directive::Ready(Ready::Resident),
                    "app" => Directive::Ready(Ready::App),
                    other => return Err(err(n, format!("unknown readiness `{other}`"))),
                }
            }
            "credentials-hide" => {
                want(1)?;
                Directive::CredentialsHide(path(args[0])?)
            }
            "credentials-own" => {
                want(1)?;
                Directive::CredentialsOwn(path(args[0])?)
            }
            other => return Err(err(n, format!("unknown directive `{other}`"))),
        };
        out.push((n, d));
    }
    if !seen_header {
        return Err(err(0, format!("no `{HEADER} {INTERFACE_VERSION}` line")));
    }
    check(&out)?;
    Ok(out.into_iter().map(|(_, d)| d).collect())
}

/// The rules beyond syntax, for a policy built in memory: exactly one
/// `ready` and one `credentials-hide`; at most one `credentials-own`
/// (a direct child of the hidden tree), `private-tmp` and `ro-cgroup`; no
/// hiding `/` or `/tmp` (the hide step stages its placeholders on `/tmp`);
/// and, beside `private-tmp`, no restriction at or under `/tmp` or
/// `/var/tmp`, because the private directories would cover it and the
/// restriction would silently not apply, nor at or under a `private-tmp`
/// source, because the source is bound writable with everything inside it.
pub fn validate(directives: &[Directive]) -> Result<(), PolicyError> {
    let numbered: Vec<(usize, Directive)> = directives.iter().cloned().map(|d| (0, d)).collect();
    check(&numbered)
}

fn under(path: &Path, root: &str) -> bool {
    path.starts_with(root)
}

fn check(ds: &[(usize, Directive)]) -> Result<(), PolicyError> {
    let last = ds.last().map_or(0, |(n, _)| *n);
    let count = |f: fn(&Directive) -> bool| ds.iter().filter(|(_, d)| f(d)).collect::<Vec<_>>();
    let ready = count(|d| matches!(d, Directive::Ready(_)));
    let hide_tree = count(|d| matches!(d, Directive::CredentialsHide(_)));
    let own = count(|d| matches!(d, Directive::CredentialsOwn(_)));
    let ptmp = count(|d| matches!(d, Directive::PrivateTmp { .. }));
    let cg = count(|d| matches!(d, Directive::RoCgroup));
    if ready.len() != 1 {
        return Err(err(
            ready.get(1).map_or(last, |x| x.0),
            "exactly one `ready` line is required",
        ));
    }
    if hide_tree.len() != 1 {
        return Err(err(
            hide_tree.get(1).map_or(last, |x| x.0),
            "exactly one `credentials-hide` line is required",
        ));
    }
    for (what, v) in [
        ("credentials-own", &own),
        ("private-tmp", &ptmp),
        ("ro-cgroup", &cg),
    ] {
        if v.len() > 1 {
            return Err(err(v[1].0, format!("`{what}` may appear once")));
        }
    }
    let tree = match &hide_tree[0].1 {
        Directive::CredentialsHide(p) => p.clone(),
        _ => unreachable!(),
    };
    if let Some((n, Directive::CredentialsOwn(p))) = own.first() {
        if p.parent() != Some(tree.as_path()) {
            return Err(err(
                *n,
                format!(
                    "`credentials-own` must be a direct child of {}",
                    encode_path(&tree)
                ),
            ));
        }
    }
    for (n, d) in ds {
        let p = match d {
            Directive::Hide { path, .. } | Directive::CredentialsHide(path) => path,
            _ => continue,
        };
        if p == Path::new("/") || p == Path::new("/tmp") {
            return Err(err(*n, format!("{} cannot be hidden", encode_path(p))));
        }
    }
    if !ptmp.is_empty() {
        let sources: Vec<&Path> = ptmp
            .iter()
            .flat_map(|(_, d)| match d {
                Directive::PrivateTmp { tmp, var_tmp } => vec![tmp.as_path(), var_tmp.as_path()],
                _ => vec![],
            })
            .collect();
        for (n, d) in ds {
            let p = match d {
                Directive::Rw { path, .. }
                | Directive::Ro { path, .. }
                | Directive::Hide { path, .. }
                | Directive::CredentialsHide(path)
                | Directive::CredentialsOwn(path) => path,
                _ => continue,
            };
            if under(p, "/tmp") || under(p, "/var/tmp") {
                return Err(err(
                    *n,
                    format!(
                        "{} is at or under /tmp or /var/tmp, which private-tmp covers",
                        encode_path(p)
                    ),
                ));
            }
            if sources.iter().any(|s| p.starts_with(s)) {
                return Err(err(
                    *n,
                    format!(
                        "{} is at or under a private-tmp source, which private-tmp binds writable",
                        encode_path(p)
                    ),
                ));
            }
        }
    }
    Ok(())
}

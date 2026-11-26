//! Remount using the mount table and systemd 255's rules.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::{errname, errno, show, Ctx};

const MS_NOSYMFOLLOW: libc::c_ulong = 256;

pub fn cstr(p: &Path) -> CString {
    // The policy refuses an escaped NUL, and paths from the kernel have none.
    CString::new(p.as_os_str().as_bytes()).expect("path with NUL")
}

/// Fields from `/proc/self/mountinfo` needed to remount without losing flags.
pub struct MountLine {
    pub mount_point: PathBuf,
    pub fstype: String,
    pub opts: String,
}

fn unescape(s: &str) -> PathBuf {
    // The mountinfo format escapes space, tab, newline and backslash as \ooo.
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 4]).unwrap_or("x"), 8)
            {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Read this process's mount table. Refuse if it is unreadable because every
/// remount requires its options.
fn mountinfo(cx: &Ctx, step: &str) -> Vec<MountLine> {
    let text = match std::fs::read_to_string("/proc/self/mountinfo") {
        Ok(t) => t,
        Err(e) => cx.fail(
            step,
            "/proc/self/mountinfo",
            e.raw_os_error().unwrap_or(libc::EIO),
        ),
    };
    let mut v = Vec::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split(' ').collect();
        let sep = match f.iter().position(|x| *x == "-") {
            Some(s) => s,
            None => continue,
        };
        if f.len() < 6 || sep + 1 >= f.len() {
            continue;
        }
        v.push(MountLine {
            mount_point: unescape(f[4]),
            opts: f[5].to_string(),
            fstype: f[sep + 1].to_string(),
        });
    }
    v
}

/// The mount list retains mountinfo order with one entry per mount point
/// under `root`.
/// For stacked mounts, keep the last line: remounting by path reaches only
/// that topmost mount.
pub fn mounts_under(cx: &Ctx, step: &str, root: &Path) -> Vec<MountLine> {
    let mut out: Vec<MountLine> = Vec::new();
    for m in mountinfo(cx, step) {
        if m.mount_point.starts_with(root) {
            out.retain(|o| o.mount_point != m.mount_point);
            out.push(m);
        }
    }
    out
}

/// Canonicalise `path` to match mountinfo paths and select its topmost mount.
fn mount_at(cx: &Ctx, step: &str, path: &Path) -> Option<MountLine> {
    let c = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    mountinfo(cx, step)
        .into_iter()
        .rev()
        .find(|m| m.mount_point == c)
}

/// Select the longest mount point prefix of the canonical path, using the
/// topmost mount when several mounts share that prefix.
pub fn mount_containing(cx: &Ctx, step: &str, path: &Path) -> Option<MountLine> {
    let c = std::fs::canonicalize(path).ok()?;
    let mut best: Option<MountLine> = None;
    for m in mountinfo(cx, step) {
        if c.starts_with(&m.mount_point)
            && best.as_ref().is_none_or(|b| {
                m.mount_point.components().count() >= b.mount_point.components().count()
            })
        {
            best = Some(m);
        }
    }
    best
}

pub fn opts_ro(opts: &str) -> bool {
    opts.split(',').any(|o| o == "ro")
}

/// The remount preserves per-mount flags and the explicit atime mode from
/// mountinfo when changing writability. User namespaces lock flags inherited
/// from the parent namespace, so dropping a locked flag would fail with `EPERM`.
/// Use mountinfo, as systemd does through libmount, rather than `statfs`:
/// querying a FUSE mount with `statfs` contacts its daemon, which may refuse.
fn remount(path: &Path, ro: bool, opts: &str) -> Result<(), i32> {
    let has = |o: &str| opts.split(',').any(|x| x == o);
    let mut f = libc::MS_REMOUNT | libc::MS_BIND;
    if ro {
        f |= libc::MS_RDONLY;
    }
    for (name, bit) in [
        ("nosuid", libc::MS_NOSUID),
        ("nodev", libc::MS_NODEV),
        ("noexec", libc::MS_NOEXEC),
        ("nosymfollow", MS_NOSYMFOLLOW),
        ("nodiratime", libc::MS_NODIRATIME),
    ] {
        if has(name) {
            f |= bit;
        }
    }
    if has("noatime") {
        f |= libc::MS_NOATIME;
    } else if has("relatime") {
        f |= libc::MS_RELATIME;
    } else {
        f |= libc::MS_STRICTATIME;
    }
    let c = cstr(path);
    if unsafe {
        libc::mount(
            std::ptr::null(),
            c.as_ptr(),
            std::ptr::null(),
            f,
            std::ptr::null(),
        )
    } < 0
    {
        return Err(errno());
    }
    Ok(())
}

fn ignored(step: &str, m: &MountLine, e: i32, want_ro: bool) {
    let why = if e == libc::ENOENT || e == libc::ENOTDIR {
        "not reachable at its path (obstructed by a later mount, or gone)"
    } else if opts_ro(&m.opts) == want_ro {
        "already in the wanted state"
    } else {
        "submount left as it was, as systemd does"
    };
    eprintln!(
        "tunel-sandbox: ignored {} ({}, {}) in {step}: {}: {why}",
        show(&m.mount_point),
        m.fstype,
        m.opts,
        errname(e)
    );
}

fn skip_autofs(step: &str, m: &MountLine) -> bool {
    if m.fstype == "autofs" {
        eprintln!(
            "tunel-sandbox: ignored {} (autofs) in {step}: not triggered",
            show(&m.mount_point)
        );
        return true;
    }
    false
}

/// Recursive remounting follows systemd 255's
/// `bind_remount_recursive_with_mountinfo` rules.
/// Skip autofs mounts to avoid triggering them. Failure on `root` is fatal.
/// Log and ignore submount failures, whether the path is obstructed or gone,
/// the mount already has the requested state, or another error occurs
/// (including FUSE or NFS errors). A failed submount retains its prior state,
/// as in systemd, and the log identifies that outcome.
pub fn remount_tree(cx: &Ctx, step: &str, root: &Path, ro: bool) {
    let ms = mounts_under(cx, step, root);
    if !ms.iter().any(|m| m.mount_point == root) {
        cx.fail(step, &show(root), libc::ENOENT);
    }
    for m in ms {
        if skip_autofs(step, &m) {
            continue;
        }
        match remount(&m.mount_point, ro, &m.opts) {
            Ok(()) => {}
            Err(e) if m.mount_point != root => ignored(step, &m, e, ro),
            Err(e) => cx.fail(step, &show(root), e),
        }
    }
}

/// The sandbox matches `ProtectSystem=strict` with one read-only remount per
/// mount point outside the API trees. Failure on `/` is fatal, as in systemd.
pub fn remount_all_readonly(cx: &Ctx, step: &str, api_trees: &[&str]) {
    for m in mounts_under(cx, step, Path::new("/")) {
        if api_trees.iter().any(|t| m.mount_point.starts_with(t)) {
            continue;
        }
        if skip_autofs(step, &m) {
            continue;
        }
        match remount(&m.mount_point, true, &m.opts) {
            Ok(()) => {}
            Err(e) if m.mount_point == Path::new("/") => cx.fail(step, "/", e),
            Err(e) => ignored(step, &m, e, true),
        }
    }
}

/// Remounting a mount the sandbox just created must succeed.
pub fn remount_exact(cx: &Ctx, step: &str, path: &Path, ro: bool) {
    let m = match mount_at(cx, step, path) {
        Some(m) => m,
        None => cx.fail(step, &show(path), libc::ENOENT),
    };
    if let Err(e) = remount(path, ro, &m.opts) {
        cx.fail(step, &show(path), e);
    }
}

/// Bind refusals use `shown` even when binding through a descriptor path.
pub fn bind(cx: &Ctx, step: &str, src: &Path, dst: &Path, rec: bool, shown: &Path) {
    let (s, d) = (cstr(src), cstr(dst));
    let f = libc::MS_BIND | if rec { libc::MS_REC } else { 0 };
    if unsafe {
        libc::mount(
            s.as_ptr(),
            d.as_ptr(),
            std::ptr::null(),
            f,
            std::ptr::null(),
        )
    } < 0
    {
        cx.fail(step, &show(shown), errno());
    }
}

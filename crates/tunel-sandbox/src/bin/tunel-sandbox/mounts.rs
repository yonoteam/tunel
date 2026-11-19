//! Reading the mount table and remounting by it, with systemd 255's rules.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::{errname, errno, show, Ctx};

const MS_NOSYMFOLLOW: libc::c_ulong = 256;

pub fn cstr(p: &Path) -> CString {
    // The policy refuses an escaped NUL, and paths from the kernel have none.
    CString::new(p.as_os_str().as_bytes()).expect("path with NUL")
}

/// One `/proc/self/mountinfo` line, the fields the view needs.
pub struct MountLine {
    pub mount_point: PathBuf,
    pub fstype: String,
    pub opts: String,
}

fn unescape(s: &str) -> PathBuf {
    // mountinfo escapes space, tab, newline and backslash as \ooo.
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

/// The mount table as this process sees it. A table that cannot be read
/// refuses: every remount decision is taken from it.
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

/// Mount points at or under `root`, each once, in mountinfo order; for a
/// point with several stacked mounts the topmost (last) line wins, because a
/// remount by path reaches only that one.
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

/// The topmost line whose mount point is exactly `path` (canonicalised, as
/// mountinfo shows canonical paths).
fn mount_at(cx: &Ctx, step: &str, path: &Path) -> Option<MountLine> {
    let c = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    mountinfo(cx, step)
        .into_iter()
        .rev()
        .find(|m| m.mount_point == c)
}

/// The topmost mount containing `path`: the longest mount point that is a
/// prefix of its canonical form.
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

/// Bind-remounts the topmost mount at `path` read-only or read-write, keeping
/// the per-mount flags `opts` (the mountinfo per-mount options field) shows.
/// In a user namespace those flags are locked on every mount inherited from
/// the parent namespace, so dropping any of them would fail with EPERM; the
/// atime mode is passed explicitly for the same reason. The flags come from
/// mountinfo, as systemd takes them (libmount), and never from statfs: a
/// statfs on a FUSE mount is a request to its daemon, which may refuse it.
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

/// Prints one mount the view leaves as it was, and why.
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

/// Remounts every mount at or under `root`, mount by mount, with systemd's
/// rules (bind_remount_recursive_with_mountinfo, systemd 255): autofs mounts
/// are skipped (remounting would trigger them); a failure on `root` itself is
/// fatal; a failure on a submount is printed and ignored, whether the mount
/// is no longer reachable at its path (obstructed by a later mount, or gone),
/// already has the wanted state, or failed for any other reason (FUSE, NFS).
/// The last case leaves that submount as it was, exactly as systemd does, and
/// the line says so.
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

/// The read-only pass of `ProtectSystem=strict`: every mount outside the API
/// trees, one remount per mount point. `/` is the top-level mount of this
/// pass, and a failure there is fatal, as in systemd.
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

/// Remounts the one topmost mount at `path` (a mount the sandbox itself just
/// made); any failure is fatal.
pub fn remount_exact(cx: &Ctx, step: &str, path: &Path, ro: bool) {
    let m = match mount_at(cx, step, path) {
        Some(m) => m,
        None => cx.fail(step, &show(path), libc::ENOENT),
    };
    if let Err(e) = remount(path, ro, &m.opts) {
        cx.fail(step, &show(path), e);
    }
}

/// A bind mount of `src` onto `dst`; `shown` is the path a refusal names.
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

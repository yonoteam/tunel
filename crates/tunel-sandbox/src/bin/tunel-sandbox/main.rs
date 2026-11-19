//! tunel-sandbox: builds a resident's or an app's write boundary itself, then
//! becomes the target.
//!
//!   tunel-sandbox --interface-version
//!   tunel-sandbox --policy <file> -- <argv...>
//!
//! One process, no fork of the target (the target must stay the unit's main
//! process, which the shim's peer check relies on): unshare a user and a
//! mount namespace, map the caller's own uid and gid (never 0), build the
//! view, chdir back into it, check the target resolves there, and execve it
//! in place. The policy format is `tunel_sandbox::policy`.
//!
//! Any step that fails prints one line, `tunel-sandbox: <step> <path>:
//! <errno>`, writes the same line into the app shape's status pipe, and exits
//! 70 before execve, so nothing runs with less than the policy asked for. The
//! namespace steps are named `unshare`, `setgroups`, `uid_map` and `gid_map`;
//! `tunel-cp` tells a sandbox that cannot create its namespace from any other
//! refusal by those names.
//!
//! The view is built by kind, in this order: the read-only pass
//! (`ProtectSystem=strict`, `ProtectHome=read-only`), the `rw`/`ro` binds
//! (ordered by real path, parents first and `ro` after `rw` at one path, so
//! a read-only pin inside a writable path holds), the
//! hides and the credential cover, private `/tmp` and `/var/tmp`, and the
//! read-only cgroup tree. The private tmp sources and the unit's own
//! credential directory are opened before anything is hidden, and bound
//! through those descriptors, so a hide above them does not stop them.

mod helper;
mod mounts;
mod sdnotify;

use std::ffi::{CString, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};

use mounts::{
    bind, cstr, mount_containing, opts_ro, remount_all_readonly, remount_exact, remount_tree,
};
use tunel_sandbox::policy::{self, Directive, Ready, INTERFACE_VERSION};

const EXIT_REFUSED: i32 = 70;
const EXIT_USAGE: i32 = 64;

/// The largest policy file read. A real one is a few kilobytes.
const POLICY_MAX: u64 = 1 << 20;

/// Mount points the read-only pass leaves alone, as ProtectSystem=strict does
/// (its table keeps /proc, /sys and /dev writable and makes everything else,
/// /run included, read-only). The cgroup tree under /sys is the `ro-cgroup`
/// entry's business, as ProtectControlGroups= is systemd's.
const API_TREES: &[&str] = &["/proc", "/sys", "/dev"];

/// ProtectHome=read-only.
const HOME_TREES: &[&str] = &["/home", "/root", "/run/user"];

/// Where the hide step briefly mounts the tmpfs that holds its placeholders.
/// Targets are opened before it is mounted and bound through those
/// descriptors, so a target under this path is still reached. Its inode
/// budget holds the root, the shared directory and file placeholders, the
/// credential cover and the one mount point inside it.
const STAGING: &str = "/tmp";
const STAGING_OPTS: &str = "mode=0700,size=64k,nr_inodes=16";

/// What a refusal needs: the app shape's status pipe, when there is one.
pub struct Ctx {
    status_fd: Option<RawFd>,
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn errname(e: i32) -> &'static str {
    match e {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EACCES => "EACCES",
        libc::EINVAL => "EINVAL",
        libc::EROFS => "EROFS",
        libc::ENOTDIR => "ENOTDIR",
        libc::EEXIST => "EEXIST",
        libc::EBUSY => "EBUSY",
        libc::ENOSYS => "ENOSYS",
        libc::ENOEXEC => "ENOEXEC",
        libc::ECHILD => "ECHILD",
        libc::ELOOP => "ELOOP",
        libc::ENOSPC => "ENOSPC",
        libc::ENXIO => "ENXIO",
        libc::EISDIR => "EISDIR",
        libc::E2BIG => "E2BIG",
        libc::EIO => "EIO",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        _ => "E?",
    }
}

/// A path as a refusal line prints it: control bytes and `%` escaped, so a
/// path can never end the line early or forge a second one.
pub fn show(p: &Path) -> String {
    let mut out = String::new();
    for ch in String::from_utf8_lossy(p.as_os_str().as_bytes()).chars() {
        if ch.is_control() || ch == '%' {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

impl Ctx {
    /// Refuses: names the step, the path and the errno, records the same
    /// line for the helper when there is one, and exits 70. Nothing has been
    /// executed.
    pub fn fail(&self, step: &str, path: &str, e: i32) -> ! {
        let desc = std::io::Error::from_raw_os_error(e);
        self.refuse(&format!("{step} {path}: {} ({desc})", errname(e)))
    }

    fn refuse(&self, what: &str) -> ! {
        let line = format!("tunel-sandbox: {what}\n");
        let _ = std::io::stderr().write_all(line.as_bytes());
        if let Some(fd) = self.status_fd {
            unsafe { libc::write(fd, line.as_ptr() as *const _, line.len()) };
        }
        std::process::exit(EXIT_REFUSED);
    }
}

fn usage() -> ! {
    eprintln!("usage: tunel-sandbox --interface-version\n       tunel-sandbox --policy <file> -- <argv...>");
    std::process::exit(EXIT_USAGE);
}

fn write_proc(cx: &Ctx, step: &str, file: &str, data: &str) {
    match std::fs::OpenOptions::new().write(true).open(file) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(data.as_bytes()) {
                cx.fail(step, file, e.raw_os_error().unwrap_or(libc::EIO));
            }
        }
        Err(e) => cx.fail(step, file, e.raw_os_error().unwrap_or(libc::EIO)),
    }
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

/// `O_PATH` descriptor for `path`; `dir` adds `O_DIRECTORY`.
fn open_path(path: &Path, dir: bool) -> Result<RawFd, i32> {
    let c = cstr(path);
    let flags = libc::O_PATH | libc::O_CLOEXEC | if dir { libc::O_DIRECTORY } else { 0 };
    let fd = unsafe { libc::open(c.as_ptr(), flags) };
    if fd < 0 {
        Err(errno())
    } else {
        Ok(fd)
    }
}

fn via(fd: RawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{fd}"))
}

/// The directory a `private-tmp` source names, opened and checked: a
/// directory of mode 1777, as systemd's private tmp is.
fn open_tmp_source(cx: &Ctx, host: &Path) -> RawFd {
    let fd = open_path(host, true).unwrap_or_else(|e| cx.fail("private-tmp", &show(host), e));
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } < 0 {
        cx.fail("private-tmp", &show(host), errno());
    }
    if st.st_mode & 0o7777 != 0o1777 {
        cx.fail("private-tmp", &show(host), libc::EINVAL);
    }
    fd
}

/// Finds the target in the new view: a path, or the first match on $PATH.
/// It must be a regular file with an execute bit that access(2) accepts.
fn resolve(cx: &Ctx, argv0: &OsString) -> PathBuf {
    let shown = Path::new(argv0);
    let candidates: Vec<PathBuf> = if argv0.as_bytes().contains(&b'/') {
        vec![PathBuf::from(argv0)]
    } else {
        let path =
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
        path.as_bytes()
            .split(|&b| b == b':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(std::ffi::OsStr::from_bytes(d)).join(argv0))
            .collect()
    };
    let mut last = libc::ENOENT;
    for c in &candidates {
        match std::fs::metadata(c) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {
                let cs = cstr(c);
                if unsafe { libc::access(cs.as_ptr(), libc::X_OK) } == 0 {
                    return c.clone();
                }
                last = errno();
            }
            Ok(_) => last = libc::EACCES,
            Err(e) => {
                if e.raw_os_error() != Some(libc::ENOENT) {
                    last = e.raw_os_error().unwrap_or(libc::EACCES);
                }
            }
        }
    }
    cx.fail("resolve", &show(shown), last);
}

fn read_policy(cx: &Ctx, file: &Path) -> Vec<Directive> {
    use std::io::Read;
    let f = std::fs::File::open(file)
        .unwrap_or_else(|e| cx.fail("policy", &show(file), e.raw_os_error().unwrap_or(0)));
    let mut text = String::new();
    match f.take(POLICY_MAX + 1).read_to_string(&mut text) {
        Ok(n) if n as u64 > POLICY_MAX => cx.fail("policy", &show(file), libc::E2BIG),
        Ok(_) => {}
        Err(e) => cx.fail(
            "policy",
            &show(file),
            e.raw_os_error().unwrap_or(libc::EINVAL),
        ),
    }
    match policy::parse(&text) {
        Ok(d) => d,
        Err(e) => cx.refuse(&format!("policy {}: EINVAL ({e})", show(file))),
    }
}

/// The textual check in the policy cannot see symlinks: refuse a restriction
/// whose real location is at or under /tmp or /var/tmp beside private-tmp,
/// since the private directories would cover it; or at or under a
/// private-tmp source, since that source is bound recursively onto /tmp and
/// remounted read-write throughout, so a pin, hide or cover placed inside it
/// would be copied there and made writable.
fn refuse_covered_by_private_tmp(cx: &Ctx, ds: &[Directive]) {
    let sources: Vec<&Path> = ds
        .iter()
        .flat_map(|d| match d {
            Directive::PrivateTmp { tmp, var_tmp } => vec![tmp.as_path(), var_tmp.as_path()],
            _ => vec![],
        })
        .collect();
    if sources.is_empty() {
        return;
    }
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let covered: Vec<PathBuf> = ["/tmp", "/var/tmp"]
        .iter()
        .map(|r| real(Path::new(r)))
        .collect();
    let sources: Vec<PathBuf> = sources.into_iter().map(real).collect();
    for d in ds {
        let p = match d {
            Directive::Rw { path, .. }
            | Directive::Ro { path, .. }
            | Directive::Hide { path, .. }
            | Directive::CredentialsHide(path)
            | Directive::CredentialsOwn(path) => path,
            _ => continue,
        };
        if let Ok(c) = std::fs::canonicalize(p) {
            if covered.iter().any(|r| c.starts_with(r)) {
                cx.refuse(&format!(
                    "policy {}: EINVAL (it resolves under /tmp or /var/tmp, which private-tmp covers)",
                    show(p)
                ));
            }
            if sources.iter().any(|r| c.starts_with(r)) {
                cx.refuse(&format!(
                    "policy {}: EINVAL (it resolves under a private-tmp source, which private-tmp binds writable)",
                    show(p)
                ));
            }
        }
    }
}

fn main() {
    let mut cx = Ctx { status_fd: None };
    let mut args = std::env::args_os().skip(1);
    let mut policy_file: Option<PathBuf> = None;
    let mut target: Vec<OsString> = Vec::new();
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--interface-version") if policy_file.is_none() => {
                if args.next().is_some() {
                    usage();
                }
                println!("{INTERFACE_VERSION}");
                return;
            }
            Some("--policy") if policy_file.is_none() => {
                policy_file = Some(PathBuf::from(args.next().unwrap_or_else(|| usage())));
            }
            Some("--") => {
                target = args.by_ref().collect();
                break;
            }
            _ => usage(),
        }
    }
    let policy_file = policy_file.unwrap_or_else(|| usage());
    if target.is_empty() {
        usage();
    }

    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let cwd = std::env::current_dir()
        .unwrap_or_else(|e| cx.fail("chdir", "getcwd", e.raw_os_error().unwrap_or(0)));
    let ds = read_policy(&cx, &policy_file);
    refuse_covered_by_private_tmp(&cx, &ds);

    if ds.contains(&Directive::Ready(Ready::App)) {
        // The helper tells a target that has run from this binary that died
        // before its execve by comparing images; without our own, it cannot.
        let own_exe = std::fs::read_link("/proc/self/exe").unwrap_or_else(|e| {
            cx.fail(
                "helper",
                "/proc/self/exe",
                e.raw_os_error().unwrap_or(libc::EIO),
            )
        });
        cx.status_fd = Some(helper::spawn(&cx, &own_exe));
    }

    if uid == 0 || gid == 0 {
        cx.fail("identity", "refusing uid or gid 0", libc::EPERM);
    }
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0 {
        cx.fail("unshare", "CLONE_NEWUSER|CLONE_NEWNS", errno());
    }
    write_proc(&cx, "setgroups", "/proc/self/setgroups", "deny");
    write_proc(
        &cx,
        "uid_map",
        "/proc/self/uid_map",
        &format!("{uid} {uid} 1\n"),
    );
    write_proc(
        &cx,
        "gid_map",
        "/proc/self/gid_map",
        &format!("{gid} {gid} 1\n"),
    );

    // Private, not slave as systemd does: nothing mounted on the host later
    // propagates into the view.
    let root = cstr(Path::new("/"));
    if unsafe {
        libc::mount(
            std::ptr::null(),
            root.as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        )
    } < 0
    {
        cx.fail("private", "/", errno());
    }

    remount_all_readonly(&cx, "readonly", API_TREES);

    // ProtectHome=read-only. Normally already true after the pass above; a
    // tree that is not, is bound onto itself and made read-only.
    for h in HOME_TREES {
        let hp = Path::new(h);
        if !hp.exists() {
            continue;
        }
        match mount_containing(&cx, "home", hp) {
            Some(m) if opts_ro(&m.opts) => {}
            Some(_) => {
                bind(&cx, "home", hp, hp, true, hp);
                remount_tree(&cx, "home", hp, true);
            }
            None => cx.fail("home", h, libc::ENOENT),
        }
    }

    build_binds(&cx, &ds);
    let (tmp_fds, own) = open_before_hiding(&cx, &ds);
    build_hides(&cx, &ds, own);
    if let Some((tmp_fd, var_tmp_fd)) = tmp_fds {
        for (fd, inside) in [(tmp_fd, "/tmp"), (var_tmp_fd, "/var/tmp")] {
            let ip = Path::new(inside);
            bind(&cx, "private-tmp", &via(fd), ip, true, ip);
            unsafe { libc::close(fd) };
            remount_tree(&cx, "private-tmp", ip, false);
        }
    }
    if ds.contains(&Directive::RoCgroup) {
        remount_tree(&cx, "ro-cgroup", Path::new("/sys/fs/cgroup"), true);
    }

    // Re-enter the working directory through the new mounts: the old cwd
    // still points into the mount underneath them.
    let cc = cstr(&cwd);
    if unsafe { libc::chdir(cc.as_ptr()) } < 0 {
        cx.fail("chdir", &show(&cwd), errno());
    }

    let path = resolve(&cx, &target[0]);
    exec(&cx, &path, &target);
}

/// rw / ro, ordered by where each path really is: a mount lands where its
/// path resolves, so every path is canonicalised first, then bound parent
/// first and, at the same path, `ro` after `rw`. A read-only pin inside a
/// writable path is therefore always bound after it and stays on top; the
/// writable path's recursive self-bind and read-write remount never meet it.
/// Ordering by the literal path instead would let a pin reached through a
/// symlink be bound first, copied by the writable bind and made writable.
fn build_binds(cx: &Ctx, ds: &[Directive]) {
    let mut binds: Vec<(PathBuf, bool, &Path)> = Vec::new();
    for d in ds {
        let (path, ro, optional) = match d {
            Directive::Rw { path, optional } => (path.as_path(), false, *optional),
            Directive::Ro { path, optional } => (path.as_path(), true, *optional),
            _ => continue,
        };
        match std::fs::canonicalize(path) {
            Ok(real) => binds.push((real, ro, path)),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) && optional => continue,
            Err(e) => cx.fail("binds", &show(path), e.raw_os_error().unwrap_or(0)),
        }
    }
    binds.sort_by_key(|b| (depth(&b.0), b.1));
    for (real, ro, path) in binds {
        bind(cx, "binds", &real, &real, true, path);
        remount_tree(cx, "binds", &real, ro);
    }
}

/// The unit's own credential directory, opened before the cover.
struct Own {
    fd: RawFd,
    name: OsString,
}

/// Opens the private tmp sources and the unit's own credential directory
/// before anything is hidden, so a hide above either does not stop it.
fn open_before_hiding(cx: &Ctx, ds: &[Directive]) -> (Option<(RawFd, RawFd)>, Option<Own>) {
    let mut tmp = None;
    let mut own = None;
    for d in ds {
        match d {
            Directive::PrivateTmp { tmp: t, var_tmp: v } => {
                tmp = Some((open_tmp_source(cx, t), open_tmp_source(cx, v)));
            }
            Directive::CredentialsOwn(dir) => {
                let fd =
                    open_path(dir, true).unwrap_or_else(|e| cx.fail("credentials", &show(dir), e));
                // The policy only accepts a direct child, so it has a name.
                let name = dir
                    .file_name()
                    .map(|n| n.to_os_string())
                    .unwrap_or_default();
                own = Some(Own { fd, name });
            }
            _ => {}
        }
    }
    (tmp, own)
}

/// Every `hide`, as a mode-000 inode of the matching type, and the credential
/// cover, an empty directory of its own. Each target is opened first, then a
/// small tmpfs is mounted at STAGING for the placeholders, each is bound
/// through its descriptor, and the staging mount is detached again.
fn build_hides(cx: &Ctx, ds: &[Directive], own: Option<Own>) {
    let mut hides: Vec<(&Path, bool)> = ds
        .iter()
        .filter_map(|d| match d {
            Directive::Hide { path, optional } => Some((path.as_path(), *optional)),
            _ => None,
        })
        .collect();
    hides.sort_by_key(|h| depth(h.0));
    let mut targets: Vec<(&Path, RawFd, bool)> = Vec::new();
    for (path, optional) in hides {
        let m = match std::fs::metadata(path) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) && optional => continue,
            Err(e) => cx.fail("hide", &show(path), e.raw_os_error().unwrap_or(0)),
            Ok(m) => m,
        };
        let fd = open_path(path, false).unwrap_or_else(|e| cx.fail("hide", &show(path), e));
        // Anything not a directory (a file, a socket) is covered by the file
        // placeholder, as systemd does.
        targets.push((path, fd, m.is_dir()));
    }
    let tree = ds
        .iter()
        .find_map(|d| match d {
            Directive::CredentialsHide(p) => Some(p.as_path()),
            _ => None,
        })
        .unwrap_or_else(|| cx.fail("credentials", "credentials-hide", libc::EINVAL));
    let tree_fd = open_path(tree, true).unwrap_or_else(|e| cx.fail("credentials", &show(tree), e));

    let st = cstr(Path::new(STAGING));
    let fs = CString::new("tmpfs").unwrap();
    let data = CString::new(STAGING_OPTS).unwrap();
    if unsafe {
        libc::mount(
            fs.as_ptr(),
            st.as_ptr(),
            fs.as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            data.as_ptr() as *const _,
        )
    } < 0
    {
        cx.fail("hide", "staging tmpfs", errno());
    }
    let staged = |name: &str| Path::new(STAGING).join(name);
    let (d, f, cover) = (
        staged("inaccessible-dir"),
        staged("inaccessible-file"),
        staged("credentials"),
    );
    let mkdir = |p: &Path, mode: libc::mode_t, step: &str| {
        if unsafe { libc::mkdir(cstr(p).as_ptr(), mode) } < 0 {
            cx.fail(step, &format!("staging {}", show(p)), errno());
        }
    };
    let chmod = |p: &Path, mode: libc::mode_t, step: &str| {
        if unsafe { libc::chmod(cstr(p).as_ptr(), mode) } < 0 {
            cx.fail(step, &format!("staging {}", show(p)), errno());
        }
    };
    mkdir(&d, 0, "hide");
    let ffd = unsafe {
        libc::open(
            cstr(&f).as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDONLY | libc::O_CLOEXEC,
            0,
        )
    };
    if ffd < 0 {
        cx.fail("hide", "staging file", errno());
    }
    unsafe { libc::close(ffd) };
    chmod(&d, 0, "hide");
    chmod(&f, 0, "hide");

    // The credential cover: search-only with the unit's own directory's
    // mount point inside it, or mode 000 when the unit has none.
    mkdir(&cover, 0o700, "credentials");
    if let Some(o) = &own {
        mkdir(&cover.join(&o.name), 0o500, "credentials");
    }
    chmod(&cover, if own.is_some() { 0o100 } else { 0 }, "credentials");

    for (path, fd, is_dir) in &targets {
        bind(
            cx,
            "hide",
            if *is_dir { &d } else { &f },
            &via(*fd),
            false,
            path,
        );
    }
    bind(cx, "credentials", &cover, &via(tree_fd), false, tree);
    if let Some(o) = &own {
        bind(
            cx,
            "credentials",
            &via(o.fd),
            &tree.join(&o.name),
            false,
            &tree.join(&o.name),
        );
    }
    if unsafe { libc::umount2(st.as_ptr(), libc::MNT_DETACH) } < 0 {
        cx.fail("hide", "staging umount", errno());
    }
    for (path, fd, _) in &targets {
        unsafe { libc::close(*fd) };
        remount_exact(cx, "hide", path, true);
    }
    if let Some(o) = &own {
        unsafe { libc::close(o.fd) };
        remount_exact(cx, "credentials", &tree.join(&o.name), true);
    }
    unsafe { libc::close(tree_fd) };
    remount_exact(cx, "credentials", tree, true);
}

fn exec(cx: &Ctx, path: &Path, target: &[OsString]) -> ! {
    let cpath = cstr(path);
    let argv: Vec<CString> = target
        .iter()
        .map(|a| {
            CString::new(a.as_bytes())
                .unwrap_or_else(|_| cx.fail("exec", &show(path), libc::EINVAL))
        })
        .collect();
    let mut argvp: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argvp.push(std::ptr::null());
    let env: Vec<CString> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let mut b = k.into_vec();
            b.push(b'=');
            b.extend(v.into_vec());
            CString::new(b).ok()
        })
        .collect();
    let mut envp: Vec<*const libc::c_char> = env.iter().map(|e| e.as_ptr()).collect();
    envp.push(std::ptr::null());
    unsafe { libc::execve(cpath.as_ptr(), argvp.as_ptr(), envp.as_ptr()) };
    cx.fail("exec", &show(path), errno());
}

//! Installer inputs for tests that render configs through the real installer.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn scratch() -> std::io::Result<tempfile::TempDir> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    let checkout = crate_dir.parent().unwrap().parent().unwrap();
    // Preserve the short checkout alias even when scratch lives outside it.
    let root = relative(&checkout.join("tmp/t/install-fixtures"));
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root)
}

/// Socket names omit the absolute checkout prefix. Children inherit this cwd.
pub fn relative(path: &Path) -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .unwrap();
    assert_eq!(std::env::current_dir().unwrap(), crate_dir);
    let checkout = crate_dir.parent().unwrap().parent().unwrap();
    Path::new("../..").join(path.strip_prefix(checkout).unwrap())
}

pub fn executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Only `tunneld` provisions real keys. Stub programs suffice for queries and copies.
pub fn binaries() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = scratch().unwrap().keep();
        let tunneld = dir.join("tunneld");
        let source = Path::new(env!("CARGO_BIN_EXE_tunneld"));
        std::fs::hard_link(source, &tunneld).unwrap_or_else(|error| {
            panic!(
                "hard-link {} to {}: {error}. Keep CARGO_TARGET_DIR on the same filesystem as this checkout.",
                source.display(),
                tunneld.display()
            )
        });
        assert!(
            std::fs::metadata(&tunneld).unwrap().permissions().mode() & 0o111 != 0,
            "built tunneld is not executable: {}",
            tunneld.display()
        );
        for name in [
            "tunel-updated",
            "tunel-wg-helper",
            "tunel-sandbox",
            "tunel-resident",
        ] {
            executable(&dir.join(name), "#!/bin/sh\nexit 0\n");
        }
        executable(
            &dir.join("tunel-cp"),
            "#!/bin/sh\ncase \"$1\" in sandbox-interface) printf '1\\n';; check-private-tmp) exit 0;; *) exit 1;; esac\n",
        );
        executable(&dir.join("apparmor_parser"), "#!/bin/sh\nexit 0\n");
        tunneld
    })
}

/// Ordinary rendering never consults this host's AppArmor includes or policy.
pub fn path() -> std::ffi::OsString {
    let mut path = binaries().parent().unwrap().as_os_str().to_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    path
}

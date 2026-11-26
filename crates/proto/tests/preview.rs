//! Where the preview handoff socket lives when nothing names it.

use proto::preview::{default_socket_beside, PREVIEW_SOCKET_FILE_NAME};
use std::path::{Path, PathBuf};

#[test]
fn the_default_socket_is_a_sibling_of_the_control_plane_socket() {
    assert_eq!(
        default_socket_beside(Path::new("/etc/tunel/state/cp.sock")),
        PathBuf::from("/etc/tunel/state/preview.sock")
    );
}

/// `tunneld` reads `unix_socket` and `tunel-cp` reads `tunnel_socket`. The two
/// must already name the same path for the daemons to connect at all, and one
/// function derives the preview socket from that path, so the daemons also
/// agree on the second socket. Two literals could differ. A shared function
/// cannot.
#[test]
fn two_daemons_naming_one_control_plane_socket_derive_one_preview_socket() {
    let agreed = Path::new("/opt/somewhere-else/state/cp.sock");
    assert_eq!(default_socket_beside(agreed), default_socket_beside(agreed));
    assert_eq!(
        default_socket_beside(agreed),
        agreed.parent().unwrap().join(PREVIEW_SOCKET_FILE_NAME)
    );
}

/// Both daemons refuse a relative socket path before deriving from it, so no
/// deployment passes one here. The derivation must still return a name rather
/// than panic.
#[test]
fn a_path_with_no_directory_still_derives_a_name() {
    assert_eq!(
        default_socket_beside(Path::new("cp.sock")),
        PathBuf::from("preview.sock")
    );
    assert_eq!(
        default_socket_beside(Path::new("/cp.sock")),
        PathBuf::from("/preview.sock")
    );
}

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

/// The whole point of the derivation: `tunneld` is told `unix_socket` and
/// `tunel-cp` is told `tunnel_socket`, they must already be the same path or
/// neither is talking to the other, and one function turns that agreement into
/// agreement about a second socket. Two literals could drift; a shared
/// function cannot.
#[test]
fn two_daemons_naming_one_control_plane_socket_derive_one_preview_socket() {
    let agreed = Path::new("/opt/somewhere-else/state/cp.sock");
    assert_eq!(default_socket_beside(agreed), default_socket_beside(agreed));
    assert_eq!(
        default_socket_beside(agreed),
        agreed.parent().unwrap().join(PREVIEW_SOCKET_FILE_NAME)
    );
}

/// A relative or parentless path is not a deployment this ships into — both
/// daemons refuse a relative socket path long before this is reached — but it
/// must not panic on the way to that refusal.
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

//! Daemon fixture shared by the `main_cli`, `runtime_directory` and
//! `stage_script` test targets. Each target declares only the helper files it
//! uses.

use proto::testing::{wait_past, PROCESS_START};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub(crate) fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tunel-updated"))
}

/// Kills the daemon child process on drop, so a failing assertion does not
/// leave a background process running after the test.
pub(crate) struct Daemon {
    pub(crate) child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Fails at once if the daemon exits before every socket in `paths` exists.
pub(crate) fn wait_for_sockets(daemon: &mut Daemon, paths: &[&Path]) {
    wait_past(
        PROCESS_START,
        &format!("the daemon to bind {paths:?}"),
        || {
            if paths.iter().all(|p| p.exists()) {
                return Ok(Some(()));
            }
            match daemon.child.try_wait() {
                Ok(None) => Ok(None),
                Ok(Some(status)) => Err(format!("the daemon exited {status}")),
                Err(e) => Err(e.to_string()),
            }
        },
    )
}

pub(crate) fn spawn_daemon(
    store_dir: &Path,
    card_socket: &Path,
    stage_socket: &Path,
    admin_socket: &Path,
    bin_dir: &Path,
    pwa_dir: &Path,
) -> Daemon {
    let child = Command::new(bin_path())
        .arg("--store")
        .arg(store_dir)
        .arg("--admin-socket")
        .arg(admin_socket)
        .arg("run")
        .arg("--operator")
        .arg("alice")
        .arg("--card-socket")
        .arg(card_socket)
        .arg("--stage-socket")
        .arg(stage_socket)
        .arg("--bin-dir")
        .arg(bin_dir)
        .arg("--pwa-dir")
        .arg(pwa_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn `tunel-updated run`");
    Daemon { child }
}

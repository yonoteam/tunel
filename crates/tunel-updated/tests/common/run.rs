use proto::testing::{PROCESS_START, WAIT};
use std::process::{Command, Stdio};

/// Runs `cmd` to completion under a deadline. A bare `Command::output()` has
/// no bound, because `cargo test` applies no per-test timeout. The child's
/// output is collected on a separate thread so that
/// `mpsc::Receiver::recv_timeout` can bound the wait. On timeout the child is
/// killed by the pid read before the child moved into that thread, and the
/// function panics naming the command and the bound, so a hung child fails
/// the test instead of blocking it.
pub(crate) fn run_with_timeout(
    mut cmd: Command,
    what: &str,
    on_timeout: &str,
) -> std::process::Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawning {what}: {e}"));
    let pid = child.id();

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });

    match rx.recv_timeout(PROCESS_START + WAIT) {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => panic!("{what} failed: {e}"),
        Err(_) => {
            // SAFETY: `pid` was read from the live `Child` before it moved
            // into the waiter thread. `kill` with an integer signal performs
            // no memory access.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
            panic!(
                "{what} did not complete within {:?} -- {on_timeout}",
                PROCESS_START + WAIT
            );
        }
    }
}

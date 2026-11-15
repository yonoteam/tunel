use proto::testing::{PROCESS_START, WAIT};
use std::process::{Command, Stdio};

/// Runs `cmd` to completion, bounded by a real `timeout` — never a bare
/// `Command::output()`, whose only bound is `cargo test`'s own (nonexistent)
/// per-test timeout. Spawns the child, then waits for its output on a
/// separate OS thread so this function can itself apply a deadline via
/// `mpsc::Receiver::recv_timeout`; on timeout, the child is killed by pid
/// (captured before the child is moved into that thread) and this function
/// panics with a clear message naming the command and the bound, rather
/// than letting the caller's own assertions run unreachable past a hang.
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
            // into the waiter thread; `kill` with a plain integer signal is
            // not a memory operation.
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

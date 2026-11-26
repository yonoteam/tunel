//! Starting a harness briefly to ask it one question, and stopping it.
//!
//! Two checks use this: the weekly-limits check (`usage.rs`, where the reasons
//! for every property below were measured and are written down) and the
//! launch picker's Codex model list (`launch_models/codex.rs`). They share
//! everything except the question:
//!
//! - **A folder made for the one check.** Each start runs in a folder created
//!   here, owner-only and empty, inside a dedicated owner-only parent, and
//!   removed once the harness's process group is gone ([`prepare_parent`],
//!   [`in_fresh_folder`]). An empty folder has no project configuration for a
//!   harness to find.
//! - **A process group of its own, killed on every exit** (an answer, a
//!   refusal and the deadline), so a child the harness forked does not
//!   outlive it ([`converse`]). The deadline is read from a clock the caller
//!   passes, so a test can advance the clock instead of sleeping.
//! - **One check in flight, and a cache** ([`once_cached`]). A caller arriving
//!   while a check runs waits for it and shares its answer, and an answer
//!   younger than the cache lifetime is returned without starting the harness
//!   again. Repeated requests therefore cannot accumulate processes.
//!
//! The caller supplies the argv. Both callers pass a lean one (no hooks, no
//! plugins, no MCP servers), and neither falls back to a full start.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use serde_json::Value;

/// How often a wait for a line reads the clock. The wait compares the clock
/// against the deadline instead of sleeping until it, so a test can advance
/// the clock past the deadline.
const TICK: Duration = Duration::from_millis(100);

/// The most output read from a harness before reading stops. Both answers are
/// a few kilobytes. The bound limits the memory the control plane holds for a
/// harness that writes without end.
const MAX_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

/// Why a harness gave no answer. Each caller words the failure itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailure {
    /// The binary was not found.
    NotInstalled,
    /// The harness could not be started, or its folder could not be made.
    CouldNotStart,
    /// The harness started, and closed its output or reached the deadline
    /// without answering.
    DidNotAnswer,
}

/// Whether a check is running, and the last answer with the time it was
/// stamped.
pub struct Flight<T> {
    state: Mutex<FlightState<T>>,
    done: Condvar,
}

impl<T> Default for Flight<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(FlightState {
                running: false,
                last: None,
            }),
            done: Condvar::new(),
        }
    }
}

struct FlightState<T> {
    running: bool,
    last: Option<(i64, T)>,
}

/// Returns the last answer if it is younger than `cache_ms`, otherwise the
/// answer of the check already running, and otherwise the answer of `run`,
/// which this caller runs.
///
/// `now` is the clock in unix milliseconds. It measures the cached answer's
/// age and stamps the answer `run` returns.
pub fn once_cached<T: Clone>(
    flight: &Flight<T>,
    cache_ms: i64,
    now: impl Fn() -> i64,
    run: impl FnOnce() -> T,
) -> T {
    {
        let mut state = flight.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((at, last)) = &state.last {
                if now() - at < cache_ms {
                    return last.clone();
                }
            }
            if !state.running {
                break;
            }
            state = flight.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.running = true;
    }
    // The drop guard clears `running` on every exit, a panic included.
    // Without it every later caller would wait for a check that never
    // finishes.
    struct Landing<'a, T>(&'a Flight<T>, Option<(i64, T)>);
    impl<T> Drop for Landing<'_, T> {
        fn drop(&mut self) {
            let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            state.running = false;
            if let Some(answer) = self.1.take() {
                state.last = Some(answer);
            }
            self.0.done.notify_all();
        }
    }
    let mut landing = Landing(flight, None);
    let answer = run();
    landing.1 = Some((now(), answer.clone()));
    answer
}

/// Creates the dedicated parent as an owner-only directory, or resets the mode
/// of an existing one. No harness runs in the parent itself, so a leftover
/// folder in it (for example from a harness killed before its folder was
/// removed) never blocks a later check.
pub(crate) fn prepare_parent(dir: &Path) -> Result<&Path, ()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let made = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir);
    let checked = made.and_then(|()| {
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(std::io::Error::other("not a directory"));
        }
        if meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    });
    checked.map(|()| dir).map_err(|e| {
        tracing::warn!(dir = %dir.display(), error = %e, "a harness check's folder could not be made; no harness was started");
    })
}

/// Runs `ask` in a folder made for this one check, then removes it.
///
/// This process creates the folder with a random name, and `create` refuses a
/// name that already exists. The folder is therefore empty and owner-only when
/// the harness starts, and no other process can substitute a path between the
/// creation and the spawn. The folder and everything the harness wrote into
/// it are removed after `ask` returns, which is after the harness's whole
/// process group has been killed.
pub fn in_fresh_folder<T>(
    parent: &Result<&Path, ()>,
    tag: &str,
    could_not_start: impl FnOnce() -> T,
    ask: impl FnOnce(&Path) -> T,
) -> T {
    let Ok(parent) = parent else {
        return could_not_start();
    };
    let Some(dir) = make_fresh_folder(parent, tag) else {
        return could_not_start();
    };
    let answer = ask(&dir);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        tracing::warn!(dir = %dir.display(), error = %e, "a harness check's folder could not be removed");
    }
    answer
}

fn make_fresh_folder(parent: &Path, tag: &str) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let mut last = None;
    for _ in 0..4 {
        let dir = parent.join(format!("{tag}-{}", hex::encode(rand::random::<[u8; 8]>())));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                // The umask can only clear bits from 0700. The mode is set
                // explicitly anyway, so owner-only does not depend on the
                // umask.
                if let Err(e) =
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                {
                    last = Some(e);
                    let _ = std::fs::remove_dir(&dir);
                    break;
                }
                return Some(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => {
                last = Some(e);
                break;
            }
        }
    }
    tracing::warn!(parent = %parent.display(), error = ?last, "a harness check's folder could not be made");
    None
}

/// Writes one JSON message as a line and flushes it.
pub fn send(stdin: &mut ChildStdin, message: &Value) -> std::io::Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    stdin.write_all(line.as_bytes())?;
    stdin.flush()
}

/// Starts one harness in a process group of its own, writes `opening`, and
/// passes each JSON line it prints to `step` until `step` returns an answer,
/// the harness closes its output, or the deadline passes. The whole group is
/// then killed in every case. `fail` builds the result when the harness gives
/// no answer.
///
/// Stdin stays open until the kill. A harness whose stdin closes stops
/// answering, which would be reported as a harness that never answered.
#[allow(clippy::too_many_arguments)]
pub fn converse<T>(
    name: &str,
    bin: &str,
    argv: &[String],
    dir: &Path,
    deadline_ms: i64,
    now: &impl Fn() -> i64,
    opening: &[Value],
    fail: impl Fn(ProbeFailure) -> T,
    mut step: impl FnMut(&Value, &mut ChildStdin) -> Option<T>,
) -> T {
    let deadline = now().saturating_add(deadline_ms);
    let spawned = Command::new(bin)
        .args(argv)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return fail(ProbeFailure::NotInstalled)
        }
        Err(e) => {
            tracing::warn!(harness = name, bin, error = %e, "a harness could not be started for a check");
            return fail(ProbeFailure::CouldNotStart);
        }
    };
    let group = GroupKill(&mut child);
    let (Some(mut stdin), Some(stdout)) = (group.0.stdin.take(), group.0.stdout.take()) else {
        return fail(ProbeFailure::CouldNotStart);
    };
    let (tx, rx) = mpsc::channel::<String>();
    // The reader thread is detached and never joined. It ends when the pipe
    // closes, which the group kill causes. A process that left the group can
    // keep the pipe open, and a join would then block this check on that
    // process.
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout.take(MAX_OUTPUT_BYTES));
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        return;
                    }
                }
            }
        }
    });
    for message in opening {
        if send(&mut stdin, message).is_err() {
            return fail(ProbeFailure::DidNotAnswer);
        }
    }
    loop {
        if now() >= deadline {
            tracing::warn!(
                harness = name,
                "a harness did not answer a check before its deadline"
            );
            return fail(ProbeFailure::DidNotAnswer);
        }
        match rx.recv_timeout(TICK) {
            Ok(line) => {
                let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if let Some(answer) = step(&value, &mut stdin) {
                    return answer;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                tracing::warn!(
                    harness = name,
                    "a harness closed its output without answering a check"
                );
                return fail(ProbeFailure::DidNotAnswer);
            }
        }
    }
}

/// Kills a child's whole process group when dropped, then reaps the child.
struct GroupKill<'a>(&'a mut Child);

impl Drop for GroupKill<'_> {
    fn drop(&mut self) {
        // The child is the group leader, so the group id is the child's pid.
        // The group is signalled whether or not the leader has exited, because
        // a process it forked may still be in the group.
        if let Ok(pgid) = libc::pid_t::try_from(self.0.id()) {
            // SAFETY: `kill` takes plain integers and has no memory effects;
            // a negative pid names the process group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = self.0.wait();
    }
}

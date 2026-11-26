//! Runs the harness in a process group of its own and supervises its stdout.
//! The shim stays outside the group, so after stopping the group it can still
//! send the reason for the stop to the adapter before it exits.
use std::io::{self, BufReader};
use std::process::{Child, ChildStdout};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::bounded_lines::{bounded_lines, BoundedLine, MAX_HARNESS_LINE_BYTES};

pub const HISTORY_DRAIN_DEADLINE: Duration = Duration::from_secs(10);
pub const TERM_GRACE: Duration = Duration::from_millis(250);
pub const LINE_LIMIT_DETAIL: &str =
    "The resident stopped because its harness emitted a line larger than 16 MiB.";
pub const INVALID_TEXT_DETAIL: &str =
    "The resident stopped because its harness emitted invalid UTF-8 text.";
const HISTORY_LIMIT_DETAIL: &str =
    "The resident stopped because its history response exceeded the 64 MiB drain limit.";
const HISTORY_DEADLINE_DETAIL: &str =
    "The resident stopped because its history response did not finish within 10 seconds.";
const HISTORY_EOF_DETAIL: &str =
    "The resident stopped because its history response ended without a newline.";
const HISTORY_ITEM_DETAIL: &str =
    "The resident stopped because a one-item history response was larger than 16 MiB.";
const READ_ERROR_DETAIL: &str =
    "The resident stopped because its harness stdout could not be read.";

pub fn failure_subtype(invalid_text: bool, detail: &str) -> &'static str {
    if invalid_text {
        "harness_invalid_text"
    } else if detail == super::input::INPUT_FAILED_DETAIL {
        "harness_input_unavailable"
    } else {
        "harness_line_too_large"
    }
}

#[derive(Debug)]
pub enum Line {
    Complete(String),
    HistoryOverflow(u64),
    Failed {
        invalid_text: bool,
        detail: &'static str,
    },
}

impl Line {
    fn failed(detail: &'static str) -> Self {
        Self::Failed {
            invalid_text: detail == INVALID_TEXT_DETAIL,
            detail,
        }
    }
}

#[derive(Default)]
struct State {
    deadline: Option<Instant>,
    stop_requested: bool,
    stopped: bool,
    closed: bool,
}
type Shared = Arc<(Mutex<State>, Condvar)>;

/// Owns the stdout reader thread and an independent deadline thread. A
/// completed read clears the deadline under the same mutex that expiry checks,
/// so a reader that finishes after expiry cannot turn an expired drain into a
/// retry. No reader thread outlives a final stop.
pub struct Lines {
    receiver: mpsc::Receiver<Line>,
    reader: Option<JoinHandle<()>>,
    supervisor: Option<JoinHandle<()>>,
    state: Shared,
    pid: i32,
    group: bool,
    input: Option<Arc<super::input::Status>>,
    input_failure_pending: bool,
    input_failure_reported: bool,
}

fn kill_group(pid: i32, group: bool, signal: i32) {
    // In production `pid` is always the leader of a group created with
    // `process_group(0)`. When it leads no group, as with older unit-test
    // `Child` constructors, only the pid is signalled, so the shim's own
    // inherited process group is never signalled.
    unsafe {
        if group {
            libc::kill(-pid, signal);
        } else {
            libc::kill(pid, signal);
        }
    }
}

fn terminate_group(pid: i32, group: bool) {
    kill_group(pid, group, libc::SIGTERM);
    std::thread::sleep(TERM_GRACE);
    // The leader may already have exited while a descendant still holds
    // stdout open, so SIGKILL goes to the group regardless.
    kill_group(pid, group, libc::SIGKILL);
}

pub fn stdout_lines(
    stdout: ChildStdout,
    pid: u32,
    history: impl Fn(&[u8]) -> Option<(u64, bool)> + Send + 'static,
) -> Lines {
    let pid = pid as i32;
    let group = unsafe { libc::getpgid(pid) == pid };
    let state: Shared = Arc::default();
    let watch = Arc::clone(&state);
    let supervisor = std::thread::spawn(move || {
        let (lock, wake) = &*watch;
        let mut s = lock.lock().unwrap();
        loop {
            if s.closed {
                return;
            }
            if s.stop_requested {
                s.stopped = true;
                drop(s);
                terminate_group(pid, group);
                return;
            }
            if let Some(deadline) = s.deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    s.stopped = true;
                    s.deadline = None;
                    drop(s);
                    terminate_group(pid, group);
                    return;
                }
                s = wake.wait_timeout(s, left).unwrap().0;
            } else {
                s = wake.wait(s).unwrap();
            }
        }
    });
    let reading = Arc::clone(&state);
    let (tx, receiver) = mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let mut input = bounded_lines(BufReader::new(stdout), MAX_HARNESS_LINE_BYTES);
        loop {
            let mut known = None;
            let result = input.next_observed(|prefix| {
                if known.is_none() {
                    known = history(prefix);
                    if known.is_some() {
                        let mut s = reading.0.lock().unwrap();
                        s.deadline = Some(Instant::now() + HISTORY_DRAIN_DEADLINE);
                        reading.1.notify_one();
                    }
                }
            });
            let event = match result {
                Some(Ok(BoundedLine::Complete(_))) if known.is_some() && !input.was_delimited() => {
                    Line::failed(HISTORY_EOF_DETAIL)
                }
                Some(Ok(BoundedLine::Complete(line))) => Line::Complete(line),
                Some(Ok(BoundedLine::TooLong { .. })) => match known {
                    Some((id, true)) => match input.drain_history() {
                        Ok(()) => Line::HistoryOverflow(id),
                        Err(e) => Line::failed(match e.kind() {
                            io::ErrorKind::InvalidData => INVALID_TEXT_DETAIL,
                            io::ErrorKind::UnexpectedEof => HISTORY_EOF_DETAIL,
                            _ => HISTORY_LIMIT_DETAIL,
                        }),
                    },
                    Some((_, false)) => Line::failed(HISTORY_ITEM_DETAIL),
                    None => Line::failed(LINE_LIMIT_DETAIL),
                },
                Some(Err(e)) => Line::failed(if e.kind() == io::ErrorKind::InvalidData {
                    INVALID_TEXT_DETAIL
                } else {
                    READ_ERROR_DETAIL
                }),
                None => {
                    if reading.0.lock().unwrap().stopped {
                        Line::failed(HISTORY_DEADLINE_DETAIL)
                    } else {
                        break;
                    }
                }
            };
            let event = {
                let mut s = reading.0.lock().unwrap();
                let expired = s
                    .deadline
                    .is_some_and(|deadline| Instant::now() >= deadline);
                if !expired {
                    s.deadline = None;
                }
                reading.1.notify_one();
                if s.stopped || expired {
                    Line::failed(HISTORY_DEADLINE_DETAIL)
                } else {
                    event
                }
            };
            let terminal = matches!(event, Line::Failed { .. });
            if terminal {
                // A source may be waiting for a session mutex held by a
                // blocked stdin writer. The reader has already built the final
                // failure line. Terminating the group from the supervisor
                // thread unblocks that writer, so the source can deliver it.
                reading.0.lock().unwrap().stop_requested = true;
                reading.1.notify_one();
            }
            if tx.send(event).is_err() || terminal {
                break;
            }
        }
    });
    Lines {
        receiver,
        reader: Some(reader),
        supervisor: Some(supervisor),
        state,
        pid,
        group,
        input: None,
        input_failure_pending: false,
        input_failure_reported: false,
    }
}

impl Lines {
    pub fn with_input(mut self, input: Arc<super::input::Status>) -> Self {
        self.input = Some(input);
        self
    }
    fn stdout_stopping(&self) -> bool {
        let state = self.state.0.lock().unwrap();
        state.stopped || state.stop_requested
    }

    pub fn recv_timeout(&mut self, duration: Duration) -> Result<Line, mpsc::RecvTimeoutError> {
        if self.input_failure_pending && !self.stdout_stopping() {
            self.input_failure_pending = false;
            self.input_failure_reported = true;
            return Ok(Line::failed(super::input::INPUT_FAILED_DETAIL));
        }
        let result = self.receiver.recv_timeout(duration);
        // A stdin pipe error caused by the supervisor terminating the group
        // must not replace the overflow or deadline reason already built.
        if !self.input_failure_reported
            && !self.stdout_stopping()
            && self.input.as_ref().is_some_and(|input| input.failed())
        {
            if matches!(result, Ok(Line::Complete(_))) {
                // Return the completed record already received, and report the
                // input failure on the next call without waiting for stdout to
                // go idle.
                self.input_failure_pending = true;
            } else {
                self.input_failure_reported = true;
                return Ok(Line::failed(super::input::INPUT_FAILED_DETAIL));
            }
        }
        result
    }
    pub fn terminate(&mut self, child: &mut Child) {
        if self.reader.is_none() && self.supervisor.is_none() {
            return;
        }
        // Dropping the receiver also unblocks a reader waiting on the bounded
        // delivery queue.
        self.receiver = mpsc::channel().1;
        let already_stopped = {
            let mut s = self.state.0.lock().unwrap();
            let old = s.stopped;
            s.stopped = true;
            s.closed = true;
            self.state.1.notify_one();
            old
        };
        if !already_stopped {
            terminate_group(self.pid, self.group);
        }
        let _ = child.wait();
        self.join();
    }
    pub fn join(&mut self) {
        if let Some(input) = self.input.take() {
            input.stop();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.state.0.lock().unwrap().closed = true;
        self.state.1.notify_one();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::testing::{try_wait_past, PROCESS_START, WAIT};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    fn input_failure_is_not_hidden_by_stdout_eof_and_is_reported_once() {
        let mut child = Command::new("true")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = super::super::input::Input::new(child.stdin.take().unwrap());
        let status = input.status();
        child.wait().unwrap();
        input.write_all(b"undeliverable\n").unwrap();
        input.flush().unwrap();
        proto::testing::wait("the input worker to observe the closed pipe", || {
            Ok(status.failed().then_some(()))
        });
        let mut lines =
            stdout_lines(child.stdout.take().unwrap(), child.id(), |_| None).with_input(status);
        let event = lines.recv_timeout(WAIT);
        let after = lines.recv_timeout(WAIT);
        lines.join();
        assert!(
            matches!(event, Ok(Line::Failed { detail, .. }) if detail == super::super::input::INPUT_FAILED_DETAIL),
            "{event:?}"
        );
        assert!(matches!(after, Err(mpsc::RecvTimeoutError::Disconnected)));
    }

    #[test]
    fn terminal_reader_kills_even_when_nobody_consumes_its_full_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/line-envelope.mjs"
            ))
            .arg("--verbose")
            .env("ENVELOPE_MODE", "ordinary")
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        assert!(unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) } > 0);
        let mut input = super::super::input::Input::new(stdin);
        let input_status = input.status();
        input.write_all(&vec![b'x'; 64 * 1024]).unwrap();
        input.flush().unwrap();
        let mut lines = stdout_lines(child.stdout.take().unwrap(), child.id(), |_| None)
            .with_input(Arc::clone(&input_status));
        // The init line fills the single delivery slot. The overflow after it
        // must stop the group even though nothing has received either line.
        let exited = try_wait_past(
            PROCESS_START,
            "supervisor to stop the writer behind a full queue",
            || Ok(child.try_wait().map_err(|e| e.to_string())?.map(drop)),
        );
        if let Err(error) = exited {
            lines.terminate(&mut child);
            panic!("{error}");
        }
        proto::testing::wait("group termination to fail the blocked stdin write", || {
            Ok(input_status.failed().then_some(()))
        });
        assert!(matches!(lines.recv_timeout(WAIT), Ok(Line::Complete(_))));
        assert!(matches!(
            lines.recv_timeout(WAIT),
            Ok(Line::Failed {
                invalid_text: false,
                detail: LINE_LIMIT_DETAIL
            })
        ));
        lines.terminate(&mut child);
    }
}

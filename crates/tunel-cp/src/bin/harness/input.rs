//! Queues complete input records for a writer thread, so no session mutex is
//! held across pipe I/O. A harness that stops reading its stdin must not stall
//! the thread that reads its stdout.
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::bounded_lines::MAX_HARNESS_LINE_BYTES;

const MAX_QUEUED_BYTES: usize = 2 * MAX_HARNESS_LINE_BYTES;
const MAX_QUEUED_RECORDS: usize = 64;
const WRITE_DEADLINE: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
pub const INPUT_FAILED_DETAIL: &str =
    "The resident stopped because its harness stopped accepting input.";

#[derive(Default)]
pub struct Status {
    stopped: AtomicBool,
    failed: AtomicBool,
    bytes: AtomicUsize,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Status {
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.join();
    }

    fn join(&self) {
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

pub struct Input {
    sender: Option<mpsc::SyncSender<Record>>,
    staging: Vec<u8>,
    status: Arc<Status>,
}

struct Record {
    bytes: Vec<u8>,
    status: Arc<Status>,
    completed: Option<Box<dyn FnOnce(bool) + Send>>,
}
impl Record {
    fn complete(&mut self, written: bool) {
        if let Some(completed) = self.completed.take() {
            completed(written);
        }
    }
}
impl Drop for Record {
    fn drop(&mut self) {
        self.status
            .bytes
            .fetch_sub(self.bytes.len(), Ordering::AcqRel);
        self.complete(false);
    }
}

impl Input {
    pub fn new(mut stdin: ChildStdin) -> Self {
        let status = Arc::new(Status::default());
        let writing = Arc::clone(&status);
        let (sender, receiver) = mpsc::sync_channel::<Record>(MAX_QUEUED_RECORDS);
        let worker = std::thread::spawn(move || {
            let fd = stdin.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                writing.failed.store(true, Ordering::Release);
                return;
            }
            while !writing.stopped.load(Ordering::Acquire) {
                let mut record = match receiver.recv_timeout(POLL_INTERVAL) {
                    Ok(record) => record,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let result = write_record(&mut stdin, &record.bytes, &writing);
                record.complete(result.is_ok());
                if result.is_err() {
                    if !writing.stopped.load(Ordering::Acquire) {
                        writing.failed.store(true, Ordering::Release);
                    }
                    break;
                }
            }
        });
        *status.worker.lock().unwrap() = Some(worker);
        Self {
            sender: Some(sender),
            staging: Vec::new(),
            status,
        }
    }

    pub fn status(&self) -> Arc<Status> {
        Arc::clone(&self.status)
    }

    fn unavailable(&self) -> bool {
        self.status.failed() || self.status.stopped.load(Ordering::Acquire)
    }
}

fn write_record(stdin: &mut ChildStdin, mut bytes: &[u8], status: &Status) -> io::Result<()> {
    let deadline = Instant::now() + WRITE_DEADLINE;
    while !bytes.is_empty() {
        if status.stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "input stopped"));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, INPUT_FAILED_DETAIL));
        }
        match stdin.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd: stdin.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let result = unsafe { libc::poll(&mut poll, 1, POLL_INTERVAL.as_millis() as i32) };
                if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return Err(io::Error::last_os_error());
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.unavailable() {
            self.staging.clear();
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                INPUT_FAILED_DETAIL,
            ));
        }
        if bytes.len() > MAX_HARNESS_LINE_BYTES.saturating_sub(self.staging.len()) {
            self.staging.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "harness input record exceeds 16 MiB",
            ));
        }
        self.staging.reserve_exact(bytes.len());
        self.staging.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_completed(None)
    }
}

impl Input {
    pub fn flush_completed(
        &mut self,
        completed: Option<Box<dyn FnOnce(bool) + Send>>,
    ) -> io::Result<()> {
        let bytes = std::mem::take(&mut self.staging);
        if self.unavailable() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                INPUT_FAILED_DETAIL,
            ));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let n = bytes.len();
        if self
            .status
            .bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (n <= MAX_QUEUED_BYTES.saturating_sub(used)).then_some(used + n)
            })
            .is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "harness input queue is full",
            ));
        }
        let record = Record {
            bytes,
            status: Arc::clone(&self.status),
            completed,
        };
        if let Err(error) = self.sender.as_ref().unwrap().try_send(record) {
            let (kind, mut record) = match error {
                mpsc::TrySendError::Full(record) => (io::ErrorKind::WouldBlock, record),
                mpsc::TrySendError::Disconnected(record) => (io::ErrorKind::BrokenPipe, record),
            };
            // The caller reports a refused enqueue synchronously, so dropping the
            // record must not also run its completion callback.
            record.completed = None;
            return Err(io::Error::new(kind, "harness input queue unavailable"));
        }
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // An ordinary close lets the worker write every accepted record. On
        // process-group shutdown the harness source cancels through
        // `Lines::join`, which calls `Status::stop`. Each write is bounded by
        // `WRITE_DEADLINE`.
        self.sender.take();
        self.status.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::testing::{wait, WAIT};
    use std::process::{Command, Stdio};

    fn blocked_input() -> (std::process::Child, Input) {
        let mut child = Command::new("sleep")
            .arg("25")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        assert!(unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) } > 0);
        (child, Input::new(stdin))
    }

    #[test]
    fn queue_is_byte_and_record_bounded_and_cancelled_writes_are_not_delivered() {
        let (mut child, mut input) = blocked_input();
        let status = input.status();
        let (tx, rx) = mpsc::channel();
        input
            .write_all(&vec![b'x'; MAX_HARNESS_LINE_BYTES])
            .unwrap();
        input
            .flush_completed(Some(Box::new(move |written| {
                tx.send(written).unwrap();
            })))
            .unwrap();
        input
            .write_all(&vec![b'x'; MAX_HARNESS_LINE_BYTES])
            .unwrap();
        input.flush().unwrap();
        input.write_all(b"no room").unwrap();
        assert_eq!(input.flush().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(status.bytes.load(Ordering::Acquire), MAX_QUEUED_BYTES);
        status.stop();
        assert!(!rx.recv_timeout(WAIT).unwrap());
        assert_eq!(status.bytes.load(Ordering::Acquire), 0);
        let _ = child.kill();
        child.wait().unwrap();

        let (mut child, mut input) = blocked_input();
        input.write_all(&vec![b'x'; 64 * 1024]).unwrap();
        input.flush().unwrap();
        let mut accepted = 0;
        for _ in 0..MAX_QUEUED_RECORDS + 2 {
            input.write_all(b"x").unwrap();
            if input.flush().is_err() {
                break;
            }
            accepted += 1;
        }
        assert!(accepted <= MAX_QUEUED_RECORDS);
        input.status.stop();
        let _ = child.kill();
        child.wait().unwrap();
    }

    #[test]
    fn normal_close_drains_and_reports_only_completed_writes() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = Input::new(child.stdin.take().unwrap());
        let (tx, rx) = mpsc::channel();
        input.write_all(b"complete record\n").unwrap();
        input
            .flush_completed(Some(Box::new(move |written| {
                tx.send(written).unwrap();
            })))
            .unwrap();
        drop(input);
        assert!(rx.recv_timeout(WAIT).unwrap());
        assert_eq!(
            child.wait_with_output().unwrap().stdout,
            b"complete record\n"
        );
    }

    #[test]
    fn asynchronous_pipe_failure_is_visible_and_does_not_report_delivered() {
        let (mut child, mut input) = blocked_input();
        let status = input.status();
        let (tx, rx) = mpsc::channel();
        input.write_all(&vec![b'x'; 64 * 1024]).unwrap();
        input
            .flush_completed(Some(Box::new(move |written| {
                tx.send(written).unwrap();
            })))
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        wait("the input worker to report the closed pipe", || {
            Ok(status.failed().then_some(()))
        });
        assert!(!rx.recv_timeout(WAIT).unwrap());
        assert_eq!(
            input.write(b"later").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        status.stop();
    }
}

//! The shared systemd slice that bounds resident and App units together,
//! outside the control plane's own budget, and the admission checks a launch
//! passes before it starts a process.

use std::io::{Read as _, Write as _};
use std::num::NonZeroUsize;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

pub const SLICE_NAME: &str = "tunel-residents.slice";
pub const UNAVAILABLE_REASON: &str =
    "Tunel could not establish the shared resident safety boundary. No resident was started.";
pub const DISK_EMERGENCY_REASON: &str = "A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.";
pub const DISK_UNAVAILABLE_REASON: &str =
    "Tunel could not read the disk safety status. No resident was started. Try again shortly.";
/// A disk decision older than three sampling intervals is treated as
/// unavailable. A completed sample that includes an unreadable path still
/// refreshes the decision. A worker that has blocked publishes nothing, so an
/// old `Allowed` decision expires instead of admitting launches indefinitely.
pub const DISK_STATUS_MAX_AGE: std::time::Duration =
    crate::daemon::disk_guard::SAMPLE_INTERVAL.saturating_mul(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskDecision {
    Pending,
    Allowed,
    Emergency,
}

pub fn admission_refusal_word(error: &anyhow::Error) -> &'static str {
    match error.to_string().as_str() {
        DISK_EMERGENCY_REASON => "disk-emergency",
        DISK_UNAVAILABLE_REASON => "disk-safety-unavailable",
        _ => "resource-safety-unavailable",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentSliceLimits {
    cpu_quota_percent: u128,
}

impl ResidentSliceLimits {
    pub fn approved(processors: NonZeroUsize) -> Self {
        Self {
            cpu_quota_percent: processors.get() as u128 * 75,
        }
    }

    pub fn argv(&self) -> Vec<String> {
        [
            "systemctl",
            "--user",
            "set-property",
            "--runtime",
            SLICE_NAME,
            "MemoryMax=26G",
            "MemorySwapMax=0",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(std::iter::once(format!(
            "CPUQuota={}%",
            self.cpu_quota_percent
        )))
        .collect()
    }
}

/// Admission state for launches. Unmanaged mode admits development fixtures,
/// but `established` never reports a boundary for it.
pub struct ResidentSafety {
    managed: bool,
    available: AtomicBool,
    rollout_pending: AtomicBool,
    proof_path: Option<PathBuf>,
    writer: Option<Mutex<RolloutWriter>>,
    admission_path: Option<PathBuf>,
    disk_admission_path: Option<PathBuf>,
    /// Holds the exclusive disk-admission lock after a failed proof write, so
    /// the `Allowed` decision still in the file cannot admit a process. Stop
    /// paths for residents and Apps take no process admission, so this lock
    /// does not block them.
    disk_latch: Mutex<Option<crate::lockfile::FileLock>>,
    disk: Mutex<Option<(DiskDecision, u64)>>,
    #[cfg(any(test, feature = "testing"))]
    disk_write_refused: AtomicBool,
}

impl ResidentSafety {
    pub fn configured(result: anyhow::Result<bool>) -> Self {
        Self {
            managed: !matches!(&result, Ok(false)),
            available: AtomicBool::new(result.is_ok()),
            rollout_pending: AtomicBool::new(false),
            proof_path: None,
            writer: None,
            admission_path: None,
            disk_admission_path: None,
            disk_latch: Mutex::new(None),
            disk: Mutex::new(Some((DiskDecision::Allowed, u64::MAX))),
            #[cfg(any(test, feature = "testing"))]
            disk_write_refused: AtomicBool::new(false),
        }
    }

    pub(crate) fn for_control_plane(
        result: anyhow::Result<bool>,
        socket: &Path,
        writer: Option<anyhow::Result<RolloutWriter>>,
    ) -> Self {
        let mut safety = Self::configured(result);
        safety.proof_path = Some(crate::lockfile::sibling(socket, ".pid"));
        safety.admission_path = Some(admission_lock_path(socket));
        safety.disk_admission_path = Some(disk_admission_lock_path(socket));
        if safety.managed {
            *safety.disk.lock().expect("disk decision") = None;
        }
        match writer {
            Some(Ok(mut writer)) => {
                // Unmanaged mode has no disk sample at startup, so the proof
                // starts as `Allowed` for fixtures. The first published
                // decision replaces this value. Later published decisions
                // still reach unmanaged one-shot commands through the file.
                if !safety.managed {
                    writer.proof.disk = Some(serde_json::json!([DiskDecision::Allowed, u64::MAX]));
                    if let Err(error) = writer.publish(RolloutState::Pending) {
                        tracing::error!(%error, "could not publish unmanaged disk fixture state");
                    }
                }
                safety.writer = Some(Mutex::new(writer));
            }
            Some(Err(error)) if safety.managed => {
                tracing::error!(%error, "could not persist rollout admission; launches refused");
                safety.available.store(false, Ordering::Release);
            }
            Some(_) | None => {}
        }
        if safety.managed && !safety.available.load(Ordering::Acquire) {
            safety.refuse();
        }
        safety
    }

    pub fn established(&self) -> bool {
        self.managed && self.allowed()
    }
    pub fn managed(&self) -> bool {
        self.managed
    }
    pub fn allowed(&self) -> bool {
        self.available.load(Ordering::Acquire)
            && !self.rollout_pending.load(Ordering::Acquire)
            && (!self.managed
                || self
                    .proof_path
                    .as_ref()
                    .is_none_or(|path| ready_proof(path)))
    }
    pub fn begin_rollout(&self) {
        self.rollout_pending.store(self.managed, Ordering::Release);
    }
    pub fn finish_rollout(&self) {
        if self.managed && self.available.load(Ordering::Acquire) {
            if let Some(writer) = &self.writer {
                let mut writer = writer.lock().expect("rollout proof writer");
                if self.available.load(Ordering::Acquire) {
                    if let Err(error) = writer.publish(RolloutState::Ready) {
                        tracing::error!(%error, "could not persist rollout completion; launches refused");
                        self.available.store(false, Ordering::Release);
                    }
                }
            }
        }
        self.rollout_pending.store(false, Ordering::Release);
    }
    pub fn refuse(&self) {
        self.available.store(false, Ordering::Release);
        if self.managed {
            if let Some(writer) = &self.writer {
                if let Err(error) = writer
                    .lock()
                    .expect("rollout proof writer")
                    .publish(RolloutState::Unavailable)
                {
                    tracing::error!(%error, "could not persist rollout refusal");
                }
            }
        }
    }
    pub fn ensure(&self) -> anyhow::Result<()> {
        self.admit().map(|_| ())
    }

    fn ensure_disk(&self) -> anyhow::Result<()> {
        let live = self
            .proof_path
            .as_ref()
            .and_then(|path| live_proof(path).ok().flatten());
        let decision = match live {
            Some(proof) => proof
                .disk
                .and_then(|disk| serde_json::from_value(disk).ok()),
            _ if self.managed && self.proof_path.is_some() => None,
            _ => *self.disk.lock().expect("disk decision"),
        };
        disk_decision_allowed(decision, boottime_ms())
    }
}

fn disk_decision_allowed(decision: Option<(DiskDecision, u64)>, now: u64) -> anyhow::Result<()> {
    let decision = decision
        .filter(|(_, at)| now.saturating_sub(*at) <= DISK_STATUS_MAX_AGE.as_millis() as u64);
    match decision {
        Some((DiskDecision::Emergency, _)) => anyhow::bail!(DISK_EMERGENCY_REASON),
        Some((DiskDecision::Allowed, _)) => Ok(()),
        _ => anyhow::bail!(DISK_UNAVAILABLE_REASON),
    }
}

#[cfg(test)]
mod disk_tests {
    use super::*;

    #[test]
    fn disk_observation_expires_only_after_three_sampling_intervals() {
        let sampled = 1000;
        let boundary = sampled + DISK_STATUS_MAX_AGE.as_millis() as u64;
        assert!(disk_decision_allowed(Some((DiskDecision::Allowed, sampled)), boundary).is_ok());
        for decision in [DiskDecision::Allowed, DiskDecision::Emergency] {
            assert_eq!(
                disk_decision_allowed(Some((decision, sampled)), boundary + 1)
                    .unwrap_err()
                    .to_string(),
                DISK_UNAVAILABLE_REASON
            );
        }
        assert_eq!(
            disk_decision_allowed(Some((DiskDecision::Emergency, sampled)), boundary)
                .unwrap_err()
                .to_string(),
            DISK_EMERGENCY_REASON
        );
        assert_eq!(
            disk_decision_allowed(Some((DiskDecision::Pending, sampled)), sampled)
                .unwrap_err()
                .to_string(),
            DISK_UNAVAILABLE_REASON
        );
        assert_eq!(
            disk_decision_allowed(None, sampled)
                .unwrap_err()
                .to_string(),
            DISK_UNAVAILABLE_REASON
        );
    }

    #[test]
    fn disk_publication_preserves_resource_readiness_and_resource_publication_preserves_disk() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("adapter.sock");
        let singleton = Arc::new(
            crate::lockfile::exclusive(&crate::lockfile::sibling(&socket, ".pid"), false).unwrap(),
        );
        let writer = RolloutWriter::begin(&socket, singleton).unwrap();
        let safety = ResidentSafety::for_control_plane(Ok(true), &socket, Some(Ok(writer)));
        safety.finish_rollout();
        assert!(safety.allowed());
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            DISK_UNAVAILABLE_REASON
        );
        safety.publish_disk(DiskDecision::Emergency).unwrap();
        safety.finish_rollout();
        assert!(safety.allowed());
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            DISK_EMERGENCY_REASON
        );
        safety.publish_disk(DiskDecision::Allowed).unwrap();
        assert!(safety.admit().is_ok());
        {
            let mut writer = safety.writer.as_ref().unwrap().lock().unwrap();
            writer.proof.disk = Some(serde_json::json!({"malformed": true}));
            writer.publish(RolloutState::Ready).unwrap();
        }
        assert!(
            safety.allowed(),
            "a malformed disk field is not failed slice setup"
        );
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            DISK_UNAVAILABLE_REASON
        );
        safety.refuse();
        safety.publish_disk(DiskDecision::Allowed).unwrap();
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            UNAVAILABLE_REASON
        );
    }
    #[test]
    fn disk_emergency_publication_waits_for_an_admitted_process_lease() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("adapter.sock");
        let singleton = Arc::new(
            crate::lockfile::exclusive(&crate::lockfile::sibling(&socket, ".pid"), false).unwrap(),
        );
        let writer = RolloutWriter::begin(&socket, singleton).unwrap();
        let safety = Arc::new(ResidentSafety::for_control_plane(
            Ok(true),
            &socket,
            Some(Ok(writer)),
        ));
        safety.finish_rollout();
        safety.publish_disk(DiskDecision::Allowed).unwrap();
        let admitted = safety.admit().unwrap();
        let publisher = safety.clone();
        let (entered, receiver) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            entered.send(()).unwrap();
            publisher.publish_disk(DiskDecision::Emergency).unwrap();
        });
        receiver.recv_timeout(proto::testing::WAIT).unwrap();
        assert!(
            safety.ensure_disk().is_ok(),
            "the admitted lease keeps its prior decision until released"
        );
        drop(admitted);
        worker.join().unwrap();
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            DISK_EMERGENCY_REASON
        );
    }

    #[test]
    fn disk_lease_contention_is_distinct_from_resource_proof_bytes_in_flight() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("adapter.sock");
        let proof_path = crate::lockfile::sibling(&socket, ".pid");
        let singleton = Arc::new(crate::lockfile::exclusive(&proof_path, false).unwrap());
        let writer = RolloutWriter::begin(&socket, singleton).unwrap();
        let safety = ResidentSafety::for_control_plane(Ok(true), &socket, Some(Ok(writer)));
        safety.finish_rollout();
        safety.publish_disk(DiskDecision::Allowed).unwrap();
        let transition =
            crate::lockfile::exclusive(&disk_admission_lock_path(&socket), false).unwrap();
        std::fs::write(&proof_path, "").unwrap();
        assert_eq!(
            safety.admit().err().unwrap().to_string(),
            DISK_UNAVAILABLE_REASON
        );
        assert_eq!(
            safety.ensure().unwrap_err().to_string(),
            DISK_UNAVAILABLE_REASON
        );
        safety
            .writer
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .publish(RolloutState::Ready)
            .unwrap();
        drop(transition);
        assert!(safety.admit().is_ok());
    }
}

impl ResidentSafety {
    #[cfg(feature = "testing")]
    pub(crate) fn refuse_disk_proof_writes(&self, refuse: bool) {
        self.disk_write_refused.store(refuse, Ordering::SeqCst);
    }

    /// Publishes a decision the disk worker has already sampled. No filesystem
    /// probe runs here. Process creation is excluded only while the decision is
    /// being written.
    pub(crate) fn publish_disk(&self, decision: DiskDecision) -> anyhow::Result<()> {
        let at = boottime_ms();
        // A publisher takes only the exclusive disk lock, never the exclusive
        // resource lock or any lifecycle, registry or App lock. Process
        // creation takes the shared resource lock, then the shared disk lock.
        let mut latch = self.disk_latch.lock().expect("disk admission latch");
        if latch.is_none() {
            *latch = self
                .disk_admission_path
                .as_ref()
                .map(|path| crate::lockfile::exclusive(path, true))
                .transpose()?;
        }
        *self.disk.lock().expect("disk decision") = Some((decision, at));
        #[cfg(any(test, feature = "testing"))]
        anyhow::ensure!(
            !self.disk_write_refused.load(Ordering::SeqCst),
            "injected complete disk proof write refusal"
        );
        if let Some(writer) = &self.writer {
            let mut writer = writer.lock().expect("rollout proof writer");
            writer.proof.disk = Some(serde_json::to_value((decision, at))?);
            let state = writer.proof.state;
            writer.publish(state)?;
        }
        // From here a `Pending` or `Emergency` decision refuses launches through
        // the durable proof. A publication error returned above, keeping the
        // exclusive lock until a later publication succeeds.
        latch.take();
        Ok(())
    }

    fn acquire_disk_lease(&self) -> anyhow::Result<Option<std::fs::File>> {
        let acquire = || -> anyhow::Result<Option<std::fs::File>> {
            self.disk_admission_path
                .as_ref()
                .map(|path| {
                    let file = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .mode(0o600)
                        .open(path)?;
                    // SAFETY: file owns a valid descriptor throughout the call.
                    let rc =
                        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
                    anyhow::ensure!(rc == 0, "disk admission is being invalidated");
                    Ok(file)
                })
                .transpose()
        };
        acquire().map_err(|error| {
            tracing::debug!(%error, "disk admission lease refused");
            anyhow::anyhow!(DISK_UNAVAILABLE_REASON)
        })
    }

    /// Takes the shared admission leases. Held through lifecycle writes and
    /// the final launch decision, they keep a replacement daemon from starting
    /// in between. The lock attempt does not block: a waiting startup turns a
    /// new command into the ordinary safety refusal instead of delaying it.
    pub fn admit(&self) -> anyhow::Result<ProcessAdmission> {
        let acquire = || -> anyhow::Result<ProcessAdmission> {
            let lease = {
                self.admission_path
                    .as_ref()
                    .map(|path| {
                        let file = std::fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .create(true)
                            .truncate(false)
                            .mode(0o600)
                            .open(path)?;
                        // SAFETY: file owns a valid descriptor throughout the call.
                        let rc =
                            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
                        anyhow::ensure!(
                            rc == 0,
                            "resource admission is being invalidated: {}",
                            std::io::Error::last_os_error()
                        );
                        Ok::<_, anyhow::Error>(file)
                    })
                    .transpose()?
            };
            Ok(ProcessAdmission {
                _lease: lease,
                _disk_lease: None,
            })
        };
        let mut guard = acquire().map_err(|error| {
            tracing::debug!(%error, "resident process admission refused");
            anyhow::anyhow!(UNAVAILABLE_REASON)
        })?;
        guard._disk_lease = self.acquire_disk_lease()?;
        anyhow::ensure!(self.allowed(), UNAVAILABLE_REASON);
        self.ensure_disk()?;
        Ok(guard)
    }
}

/// Held until the admitted lifecycle change and process creation finish.
#[must_use]
pub struct ProcessAdmission {
    _lease: Option<std::fs::File>,
    _disk_lease: Option<std::fs::File>,
}

pub fn admission_lock_path(socket: &Path) -> PathBuf {
    crate::lockfile::sibling(socket, ".resource-admission.lock")
}

pub fn disk_admission_lock_path(socket: &Path) -> PathBuf {
    crate::lockfile::sibling(socket, ".disk-admission.lock")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RolloutState {
    Pending,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RolloutProof {
    pid: u32,
    start_ticks: u64,
    boot_id: String,
    state: RolloutState,
    #[serde(default)]
    disk: Option<serde_json::Value>,
}

/// Writes the rollout proof into the singleton's pidfile, which is already
/// hidden from residents. The file is rewritten in place and never renamed,
/// because its inode carries the singleton lock. Holding that lock also keeps a
/// startup App worker from publishing after a replacement daemon has started.
pub(crate) struct RolloutWriter {
    path: PathBuf,
    proof: RolloutProof,
    _singleton: Arc<crate::lockfile::FileLock>,
}

impl RolloutWriter {
    pub(crate) fn begin(
        socket: &Path,
        singleton: Arc<crate::lockfile::FileLock>,
    ) -> anyhow::Result<Self> {
        let stat = std::fs::read_to_string("/proc/self/stat")?;
        let proof = RolloutProof {
            pid: std::process::id(),
            start_ticks: crate::launcher::parse_start_ticks(&stat)
                .ok_or_else(|| anyhow::anyhow!("could not identify the daemon's start time"))?,
            boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
                .trim()
                .to_owned(),
            state: RolloutState::Pending,
            disk: None,
        };
        let mut writer = Self {
            path: crate::lockfile::sibling(socket, ".pid"),
            proof,
            _singleton: singleton,
        };
        writer.publish(RolloutState::Pending)?;
        Ok(writer)
    }

    fn publish(&mut self, state: RolloutState) -> anyhow::Result<()> {
        self.proof.state = state;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        file.write_all(serde_json::to_string(&self.proof)?.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }
}

fn boottime_ms() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is a valid writable timespec, CLOCK_BOOTTIME is system-wide.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0 {
        return u64::MAX;
    }
    (time.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add(time.tv_nsec as u64 / 1_000_000)
}

fn ready_proof(path: &Path) -> bool {
    live_proof(path)
        .ok()
        .flatten()
        .is_some_and(|proof| proof.state == RolloutState::Ready)
}

fn live_proof(path: &Path) -> anyhow::Result<Option<RolloutProof>> {
    let mut file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let proof: RolloutProof = serde_json::from_str(&text)?;
    // A stored `ready` state does not show that its daemon still holds the
    // singleton lock. Only a failed lock attempt on this same inode shows it.
    // SAFETY: file owns this valid descriptor throughout the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(None);
    }
    if std::io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK) {
        return Ok(None);
    }
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", proof.pid))?;
    let live = crate::launcher::parse_start_ticks(&stat) == Some(proof.start_ticks)
        && !matches!(
            crate::launcher::parse_proc_state(&stat),
            None | Some('Z' | 'X')
        )
        && std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim() == proof.boot_id;
    Ok(live.then_some(proof))
}
